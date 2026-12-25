//! Oracles for kapsel-compile (REQ-KS-020, DD-KS-005):
//!
//! - determinism: every plan compiles to identical bytes twice;
//! - validity: the component validates, imports only `kapsel:shell/host`,
//!   exports only `run`;
//! - behaviour: a recording mock host (wasmtime) shows the call sequence;
//! - honesty: every decline path has a test, with its code and span;
//! - rule coverage: every rule in `RULES` is exercised by a named plan;
//! - frozen fixtures: `testdata/kapsel/compile/*.plan.json` hash to their
//!   committed `*.sha256` (re-bless with `KAPSEL_BLESS=1`);
//! - known-wrong table: `KNOWN.md` lists exactly the pinned counts.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use kapsel_compile::{CompileError, DECLINED, KNOWN_WRONG, RULES, code, compile, compile_report};
use kapsel_plan::{
    AndOrOp, Call, Grants, PAndOr, PCaseClause, PIfBranch, PLAN_SCHEMA, PPart, PPipeline,
    PRedirect, PRedirectTarget, PStage, PWord, Plan, RedirectOp, Span, Tool,
};

mod bindings {
    wasmtime::component::bindgen!({
        path: "../../wit/kapsel-shell.wit",
        world: "plan",
    });
}
use bindings::kapsel::shell::host::{self as wit, Part, RedirectOp as WOp};

// ---- plan builders ----------------------------------------------------------

fn lit(s: &str) -> PWord {
    PWord::literal(s)
}

fn var(name: &str) -> PWord {
    PWord {
        parts: vec![PPart::Var {
            name: name.into(),
            quoted: false,
        }],
    }
}

fn cap(body: Vec<PAndOr>) -> PWord {
    PWord {
        parts: vec![PPart::Capture {
            body,
            quoted: false,
        }],
    }
}

fn callw(argv: Vec<PWord>) -> Call {
    let name = argv[0].as_literal().unwrap_or_default();
    Call {
        tool: Some(Tool::Builtin(name)),
        argv,
        assignments: vec![],
        redirects: vec![],
        span: Span::new(0, 1),
    }
}

fn c(words: &str) -> PStage {
    PStage::Call(callw(words.split(' ').map(lit).collect()))
}

fn pl(stages: Vec<PStage>) -> PPipeline {
    PPipeline {
        negated: false,
        stages,
    }
}

fn one(s: PStage) -> PAndOr {
    PAndOr {
        first: pl(vec![s]),
        rest: vec![],
    }
}

fn seq(stages: Vec<PStage>) -> Vec<PAndOr> {
    stages.into_iter().map(one).collect()
}

fn plan(body: Vec<PAndOr>) -> Plan {
    Plan {
        schema: PLAN_SCHEMA.into(),
        source_sha256: String::new(),
        body,
        grants: Grants::default(),
        warnings: vec![],
    }
}

fn link(first: PStage, op: AndOrOp, second: PStage) -> Plan {
    plan(vec![PAndOr {
        first: pl(vec![first]),
        rest: vec![(op, pl(vec![second]))],
    }])
}

// ---- named plans (shared by behaviour, determinism, coverage) ---------------

fn p_single() -> Plan {
    plan(seq(vec![c("echo hello")]))
}
fn p_seq() -> Plan {
    plan(seq(vec![c("echo a"), c("echo b")]))
}
fn p_and() -> Plan {
    link(c("test a"), AndOrOp::And, c("echo b"))
}
fn p_or() -> Plan {
    link(c("test a"), AndOrOp::Or, c("echo b"))
}
fn p_not() -> Plan {
    plan(vec![PAndOr {
        first: PPipeline {
            negated: true,
            stages: vec![c("test a")],
        },
        rest: vec![],
    }])
}
fn p_pipe3() -> Plan {
    plan(vec![PAndOr {
        first: pl(vec![c("cat f"), c("sort"), c("wc -l")]),
        rest: vec![],
    }])
}
fn p_exit() -> Plan {
    plan(seq(vec![c("echo a"), c("exit 3"), c("echo b")]))
}
fn p_assign() -> Plan {
    plan(seq(vec![PStage::Call(Call {
        tool: None,
        argv: vec![],
        assignments: vec![("X".into(), lit("1")), ("Y".into(), var("X"))],
        redirects: vec![],
        span: Span::new(0, 7),
    })]))
}
fn p_for() -> Plan {
    plan(seq(vec![PStage::For {
        var: "i".into(),
        items: vec![lit("a"), lit("b"), lit("c")],
        body: seq(vec![PStage::Call(callw(vec![lit("echo"), var("i")]))]),
    }]))
}
fn p_while() -> Plan {
    plan(seq(vec![PStage::While {
        until: false,
        condition: seq(vec![c("test x")]),
        body: seq(vec![c("echo loop")]),
    }]))
}
fn p_if() -> Plan {
    plan(seq(vec![PStage::If {
        branches: vec![
            kapsel_plan::PIfBranch {
                condition: seq(vec![c("test a")]),
                body: seq(vec![c("echo one")]),
            },
            kapsel_plan::PIfBranch {
                condition: seq(vec![c("test b")]),
                body: seq(vec![c("echo two")]),
            },
        ],
        else_body: Some(seq(vec![c("echo three")])),
    }]))
}
fn p_if_no_else() -> Plan {
    plan(seq(vec![PStage::If {
        branches: vec![kapsel_plan::PIfBranch {
            condition: seq(vec![c("test a")]),
            body: seq(vec![c("echo one")]),
        }],
        else_body: None,
    }]))
}
/// `{ test a; echo one; } || echo two; { echo x; exit 4; } | cat`
fn p_brace() -> Plan {
    plan(vec![
        PAndOr {
            first: pl(vec![PStage::Brace {
                body: seq(vec![c("test a"), c("echo one")]),
            }]),
            rest: vec![(AndOrOp::Or, pl(vec![c("echo two")]))],
        },
        PAndOr {
            first: pl(vec![
                PStage::Brace {
                    body: seq(vec![c("echo x"), c("exit 4")]),
                },
                c("cat"),
            ]),
            rest: vec![],
        },
    ])
}
/// `case $x in a|b) echo ab ;; c) ;; *) echo other ;; esac`
fn p_case() -> Plan {
    plan(seq(vec![PStage::Case {
        word: var("x"),
        clauses: vec![
            PCaseClause {
                patterns: vec![lit("a"), lit("b")],
                body: seq(vec![c("echo ab")]),
            },
            PCaseClause {
                patterns: vec![lit("c")],
                body: vec![],
            },
            PCaseClause {
                patterns: vec![PWord {
                    parts: vec![PPart::Glob {
                        pattern: "*".into(),
                    }],
                }],
                body: seq(vec![c("echo other")]),
            },
        ],
    }]))
}
fn param(name: &str, op: kapsel_plan::ParamOp, word: PWord) -> PWord {
    PWord {
        parts: vec![PPart::Param {
            name: name.into(),
            op,
            word,
            quoted: false,
        }],
    }
}

// `$(( ))` builders.
use kapsel_plan::{Arith, ArithOp as AO};
fn num(v: i64) -> Arith {
    Arith::Num { value: v }
}
fn av(n: &str) -> Arith {
    Arith::Var { name: n.into() }
}
fn bin(op: AO, l: Arith, r: Arith) -> Arith {
    Arith::Binary {
        op,
        lhs: Box::new(l),
        rhs: Box::new(r),
    }
}
fn un(op: AO, a: Arith) -> Arith {
    Arith::Unary {
        op,
        arg: Box::new(a),
    }
}
fn asg(name: &str, op: Option<AO>, v: Arith) -> Arith {
    Arith::Assign {
        name: name.into(),
        op,
        value: Box::new(v),
    }
}
fn ar(e: Arith) -> PWord {
    PWord {
        parts: vec![PPart::Arith {
            expr: e,
            quoted: false,
        }],
    }
}
fn set(name: &str, w: PWord) -> PStage {
    PStage::Call(Call {
        tool: None,
        argv: vec![],
        assignments: vec![(name.into(), w)],
        redirects: vec![],
        span: Span::new(0, 1),
    })
}
/// The binary operators with an eager rhs, in the order `p_arith` prints them.
const EAGER: [AO; 16] = [
    AO::Add,
    AO::Sub,
    AO::Mul,
    AO::Div,
    AO::Rem,
    AO::Shl,
    AO::Shr,
    AO::Lt,
    AO::Le,
    AO::Gt,
    AO::Ge,
    AO::Eq,
    AO::Ne,
    AO::BitAnd,
    AO::BitXor,
    AO::BitOr,
];
/// The KC-R28 proof fixture, small enough to prove: every operator once on
/// constants, each applied to the result so far and a literal, left to right
/// (the divisors and shift counts are literal, so their checks fold); then
/// every check on variables; then short-circuit, `?:` and both assignment
/// forms; last an error inside `$(...)`. The branching parts come last, as
/// each multiplies the paths after it.
/// `echo $((((7 + 2) * 3 ... | 8)) $((-~!+1)); echo $((x / y)) $((x % y)) $((x << y)) $((x >> y));
/// echo $((p ? (q += 2) : p && (w = 1) || 4)); v=$(echo $((1 / z)))`
fn p_arith() -> Plan {
    let mut e = bin(AO::Add, num(7), num(2));
    for (op, n) in [
        (AO::Mul, 3),
        (AO::Sub, 4),
        (AO::Div, 2),
        (AO::Rem, 5),
        (AO::Shl, 1),
        (AO::Shr, 1),
        (AO::Lt, 9),
        (AO::Le, 9),
        (AO::Gt, 0),
        (AO::Ge, 0),
        (AO::Eq, 1),
        (AO::Ne, 0),
        (AO::BitAnd, 3),
        (AO::BitXor, 5),
        (AO::BitOr, 8),
    ] {
        e = bin(op, e, num(n));
    }
    let unary = un(AO::Neg, un(AO::BitNot, un(AO::Not, un(AO::Plus, num(1)))));
    let branches = Arith::Cond {
        cond: Box::new(av("p")),
        then: Box::new(asg("q", Some(AO::Add), num(2))),
        other: Box::new(bin(
            AO::Or,
            bin(AO::And, av("p"), asg("w", None, num(1))),
            num(4),
        )),
    };
    plan(seq(vec![
        PStage::Call(callw(vec![lit("echo"), ar(e), ar(unary)])),
        PStage::Call(callw(vec![
            lit("echo"),
            ar(bin(AO::Div, av("x"), av("y"))),
            ar(bin(AO::Rem, av("x"), av("y"))),
            ar(bin(AO::Shl, av("x"), av("y"))),
            ar(bin(AO::Shr, av("x"), av("y"))),
        ])),
        PStage::Call(callw(vec![lit("echo"), ar(branches)])),
        set(
            "v",
            cap(seq(vec![PStage::Call(callw(vec![
                lit("echo"),
                ar(bin(AO::Div, num(1), av("z"))),
            ]))])),
        ),
    ]))
}

/// `a=-13; echo $((a OP 3))...; echo $((-a)) $((!a)) $((~a)) $((+a))
/// $((a && 0)) $((0 || a)) $((a ? 4 : 5)); echo $((n = a * 2)) $((n -= 1));
/// y=$(echo $((1 / z))); echo $y; s=64; echo $((5 >> s)); echo never`
fn p_arith_dash() -> Plan {
    let mut ops: Vec<PWord> = vec![lit("echo")];
    ops.extend(EAGER.iter().map(|op| ar(bin(*op, av("a"), num(3)))));
    plan(seq(vec![
        set("a", lit("-13")),
        PStage::Call(callw(ops)),
        PStage::Call(callw(vec![
            lit("echo"),
            ar(un(AO::Neg, av("a"))),
            ar(un(AO::Not, av("a"))),
            ar(un(AO::BitNot, av("a"))),
            ar(un(AO::Plus, av("a"))),
            ar(bin(AO::And, av("a"), num(0))),
            ar(bin(AO::Or, num(0), av("a"))),
            ar(Arith::Cond {
                cond: Box::new(av("a")),
                then: Box::new(num(4)),
                other: Box::new(num(5)),
            }),
        ])),
        PStage::Call(callw(vec![
            lit("echo"),
            ar(asg("n", None, bin(AO::Mul, av("a"), num(2)))),
            ar(asg("n", Some(AO::Sub), num(1))),
        ])),
        set(
            "y",
            cap(seq(vec![PStage::Call(callw(vec![
                lit("echo"),
                ar(bin(AO::Div, num(1), av("z"))),
            ]))])),
        ),
        PStage::Call(callw(vec![lit("echo"), var("y")])),
        set("s", lit("64")),
        PStage::Call(callw(vec![lit("echo"), ar(bin(AO::Shr, num(5), av("s")))])),
        c("echo never"),
    ]))
}
/// `echo ${a:-x}; y=$(echo ${b:?m}); echo $y; echo ${c:?} | cat`
fn p_param() -> Plan {
    use kapsel_plan::ParamOp;
    plan(vec![
        one(PStage::Call(callw(vec![
            lit("echo"),
            param("a", ParamOp::Default, lit("x")),
        ]))),
        one(PStage::Call(Call {
            tool: None,
            argv: vec![],
            assignments: vec![(
                "y".into(),
                cap(seq(vec![PStage::Call(callw(vec![
                    lit("echo"),
                    param("b", ParamOp::Error, lit("m")),
                ]))])),
            )],
            redirects: vec![],
            span: Span::new(0, 1),
        })),
        one(PStage::Call(callw(vec![lit("echo"), var("y")]))),
        PAndOr {
            first: pl(vec![
                PStage::Call(callw(vec![
                    lit("echo"),
                    param("c", ParamOp::Error, PWord { parts: vec![] }),
                ])),
                c("cat"),
            ]),
            rest: vec![],
        },
    ])
}
fn p_until() -> Plan {
    plan(seq(vec![PStage::While {
        until: true,
        condition: seq(vec![c("test x")]),
        body: seq(vec![c("echo loop")]),
    }]))
}
fn p_capture() -> Plan {
    plan(seq(vec![PStage::Call(callw(vec![
        lit("echo"),
        cap(seq(vec![c("cat f")])),
    ]))]))
}
fn p_redirects() -> Plan {
    let mut call = callw(vec![lit("cat")]);
    call.redirects = vec![
        PRedirect {
            fd: 0,
            op: RedirectOp::Read,
            target: PRedirectTarget::Word { word: lit("in") },
        },
        PRedirect {
            fd: 1,
            op: RedirectOp::Write,
            target: PRedirectTarget::Word { word: lit("out") },
        },
        PRedirect {
            fd: 1,
            op: RedirectOp::Append,
            target: PRedirectTarget::Word { word: var("LOG") },
        },
        PRedirect {
            fd: 2,
            op: RedirectOp::DupOut,
            target: PRedirectTarget::Fd { fd: 1 },
        },
        PRedirect {
            fd: 0,
            op: RedirectOp::DupIn,
            target: PRedirectTarget::Fd { fd: 3 },
        },
        PRedirect {
            fd: 0,
            op: RedirectOp::Heredoc,
            target: PRedirectTarget::Heredoc {
                body: PWord {
                    parts: vec![PPart::Lit {
                        text: "body\n".into(),
                        quoted: true,
                    }],
                },
            },
        },
    ];
    plan(seq(vec![PStage::Call(call)]))
}
fn p_nested_capture() -> Plan {
    // echo x | grep $(cat p | head -n1)
    let inner = vec![PAndOr {
        first: pl(vec![c("cat p"), c("head -n1")]),
        rest: vec![],
    }];
    let grep = PStage::Call(callw(vec![lit("grep"), cap(inner)]));
    plan(vec![PAndOr {
        first: pl(vec![c("echo x"), grep]),
        rest: vec![],
    }])
}
fn p_glob_parts() -> Plan {
    let word = PWord {
        parts: vec![
            PPart::Lit {
                text: "a".into(),
                quoted: true,
            },
            PPart::Var {
                name: "X".into(),
                quoted: true,
            },
            PPart::Glob {
                pattern: "*.txt".into(),
            },
        ],
    };
    plan(seq(vec![PStage::Call(callw(vec![lit("ls"), word]))]))
}
fn p_capture_assign_redirect() -> Plan {
    // X=$(echo v) cat > $(echo out) — captures run in order: argv, redirects, assignments
    let mut call = callw(vec![lit("cat")]);
    call.redirects = vec![PRedirect {
        fd: 1,
        op: RedirectOp::Write,
        target: PRedirectTarget::Word {
            word: cap(seq(vec![c("echo out")])),
        },
    }];
    call.assignments = vec![("X".into(), cap(seq(vec![c("echo v")])))];
    plan(seq(vec![PStage::Call(call)]))
}
/// `X=1 Y=$(echo v) > $(echo out); echo $X$Y`: assignments and a redirect
/// but no command name (KC-R23). Captures run in expansion order
/// (redirections, then assignments); the assignments persist.
fn p_assign_redirect() -> Plan {
    plan(seq(vec![
        PStage::Call(Call {
            tool: None,
            argv: vec![],
            assignments: vec![
                ("X".into(), lit("1")),
                ("Y".into(), cap(seq(vec![c("echo v")]))),
            ],
            redirects: vec![PRedirect {
                fd: 1,
                op: RedirectOp::Write,
                target: PRedirectTarget::Word {
                    word: cap(seq(vec![c("echo out")])),
                },
            }],
            span: Span::new(0, 30),
        }),
        PStage::Call(callw(vec![
            lit("echo"),
            PWord {
                parts: vec![
                    PPart::Var {
                        name: "X".into(),
                        quoted: false,
                    },
                    PPart::Var {
                        name: "Y".into(),
                        quoted: false,
                    },
                ],
            },
        ])),
    ]))
}
/// `X=$(false); echo $?`: the assignment's status is the substitution's.
fn p_assign_capture() -> Plan {
    plan(seq(vec![
        PStage::Call(Call {
            tool: None,
            argv: vec![],
            assignments: vec![("X".into(), cap(seq(vec![c("false")])))],
            redirects: vec![],
            span: Span::new(0, 12),
        }),
        PStage::Call(callw(vec![lit("echo"), var("?")])),
    ]))
}

fn all_plans() -> Vec<(&'static str, Plan)> {
    vec![
        ("single", p_single()),
        ("seq", p_seq()),
        ("and", p_and()),
        ("or", p_or()),
        ("not", p_not()),
        ("pipe3", p_pipe3()),
        ("exit", p_exit()),
        ("assign", p_assign()),
        ("for", p_for()),
        ("while", p_while()),
        ("until", p_until()),
        ("if", p_if()),
        ("if_no_else", p_if_no_else()),
        ("brace", p_brace()),
        ("case", p_case()),
        ("param", p_param()),
        ("arith", p_arith()),
        ("capture", p_capture()),
        ("redirects", p_redirects()),
        ("nested_capture", p_nested_capture()),
        ("glob_parts", p_glob_parts()),
        ("capture_assign_redirect", p_capture_assign_redirect()),
        ("sub_assign", p_sub_assign()),
        ("sub_exit", p_sub_exit()),
        ("stage_exit", p_stage_exit()),
        ("assign_capture", p_assign_capture()),
        ("assign_redirect", p_assign_redirect()),
        ("empty", plan(vec![])),
    ]
}

// ---- recording mock host ----------------------------------------------------

/// Session state a subshell scope saves and restores.
#[derive(Default, Clone)]
struct State {
    vars: BTreeMap<String, String>,
    status: u32,
}

/// Records every host call, and models just enough of a shell to check
/// subshell semantics: variables, `$?`, scopes, pipe buffers, and the
/// built-ins `echo` (writes its expanded args), `true`, `false`, `exit n`.
#[derive(Default)]
struct Mock {
    log: Vec<String>,
    /// Statuses per argv[0], consumed in order; overrides the built-in model.
    script: BTreeMap<String, VecDeque<u32>>,
    pipes: u32,
    lists: Vec<Vec<String>>,
    state: State,
    saved: Vec<State>,
    bufs: BTreeMap<u32, String>,
    /// What reached the session's stdout (handle 0).
    out: String,
    /// The last `site` id, consumed by the next call.
    site: Option<u32>,
    /// (site id, argv[0] as written) per call, in call order.
    sites: Vec<(Option<u32>, String)>,
}

impl Mock {
    fn expand(&self, w: &[Part]) -> String {
        w.iter()
            .map(|p| match p {
                Part::Lit(l) => l.text.clone(),
                Part::Var(v) if v.name == "?" => self.state.status.to_string(),
                Part::Var(v) => self.state.vars.get(&v.name).cloned().unwrap_or_default(),
                Part::Glob(g) => g.clone(),
                Part::Captured(c) => {
                    let s = self.bufs.get(&c.pipe).cloned().unwrap_or_default();
                    s.trim_end_matches('\n').to_owned()
                }
            })
            .collect()
    }
}

fn render(w: &[Part]) -> String {
    w.iter()
        .map(|p| match p {
            Part::Lit(l) if l.quoted => format!("\"{}\"", l.text),
            Part::Lit(l) => l.text.clone(),
            Part::Var(v) if v.quoted => format!("\"${}\"", v.name),
            Part::Var(v) => format!("${}", v.name),
            Part::Glob(g) => g.clone(),
            Part::Captured(c) => format!("<cap{}>", c.pipe),
        })
        .collect()
}

impl wit::Host for Mock {
    fn pipe(&mut self) -> u32 {
        self.pipes += 1;
        self.log.push(format!("pipe -> {}", self.pipes));
        self.pipes
    }

    fn call(
        &mut self,
        argv: Vec<wit::Word>,
        assignments: Vec<(String, wit::Word)>,
        redirects: Vec<wit::Redirect>,
        stdin: u32,
        stdout: u32,
    ) -> u32 {
        let words: Vec<String> = argv.iter().map(|w| render(w)).collect();
        let mut line = format!("call {} <{stdin} >{stdout}", words.join(" "));
        for (n, v) in &assignments {
            line.push_str(&format!(" {n}={}", render(v)));
        }
        for r in &redirects {
            let op = match r.op {
                WOp::Read => "<",
                WOp::Write => ">",
                WOp::Append => ">>",
                WOp::DupOut => ">&",
                WOp::DupIn => "<&",
                WOp::Heredoc => "<<",
            };
            line.push_str(&format!(
                " {}{op}[{}]{}",
                r.fd,
                render(&r.target),
                r.target_fd
            ));
        }
        self.log.push(line);
        let site = self.site.take();
        self.sites.push((site, words[0].clone()));
        let args: Vec<String> = argv.iter().map(|w| self.expand(w)).collect();
        let modelled = match args[0].as_str() {
            "echo" => {
                let text = args[1..].join(" ") + "\n";
                match stdout {
                    0 => self.out.push_str(&text),
                    h => self.bufs.entry(h).or_default().push_str(&text),
                }
                0
            }
            "false" => 1,
            "exit" => 256 + args.get(1).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0),
            _ => 0,
        };
        self.script
            .get_mut(&words[0])
            .and_then(|q| q.pop_front())
            .unwrap_or(modelled)
    }

    fn case_match(&mut self, subject: wit::Word, patterns: Vec<wit::Word>) -> bool {
        let ps: Vec<String> = patterns.iter().map(|w| render(w)).collect();
        self.log.push(format!(
            "case-match {} [{}]",
            render(&subject),
            ps.join("|")
        ));
        self.script
            .get_mut("case-match")
            .and_then(|q| q.pop_front())
            .unwrap_or(0)
            != 0
    }

    /// Logs the call; the scripted result 0 is a `:?` error. Otherwise a new
    /// pipe holds the variable's value, or the word when it is unset or
    /// empty (the `:-` model; enough to see which word reached the host).
    fn param(&mut self, name: String, op: wit::ParamOp, word: wit::Word) -> u32 {
        self.log
            .push(format!("param {name} {op:?} [{}]", render(&word)));
        if self.script.get_mut("param").and_then(|q| q.pop_front()) == Some(0) {
            return 0;
        }
        self.pipes += 1;
        let v = self.state.vars.get(&name).cloned().unwrap_or_default();
        let text = if v.is_empty() { self.expand(&word) } else { v };
        self.bufs.insert(self.pipes, text);
        self.pipes
    }

    fn set_var(&mut self, name: String, value: wit::Word) {
        self.log.push(format!("set-var {name}={}", render(&value)));
        let v = self.expand(&value);
        self.state.vars.insert(name, v);
    }

    fn set_status(&mut self, status: u32) {
        self.log.push(format!("set-status {status}"));
        self.state.status = status;
    }

    fn expand_list(&mut self, words: Vec<wit::Word>) -> (u32, u32) {
        let ws: Vec<String> = words.iter().map(|w| render(w)).collect();
        let items: Vec<String> = words.iter().map(|w| self.expand(w)).collect();
        self.lists.push(items);
        let id = self.lists.len() as u32;
        self.log
            .push(format!("expand-list {} -> {id}", ws.join(" ")));
        (id, words.len() as u32)
    }

    fn bind_item(&mut self, name: String, list: u32, index: u32) {
        self.log.push(format!("bind-item {name} {list} {index}"));
        let v = self.lists[list as usize - 1][index as usize].clone();
        self.state.vars.insert(name, v);
    }

    fn scope_push(&mut self) {
        self.log.push("scope-push".into());
        self.saved.push(self.state.clone());
    }

    fn scope_pop(&mut self) {
        self.log.push("scope-pop".into());
        self.state = self.saved.pop().expect("scope-pop without scope-push");
    }

    fn site(&mut self, id: u32) {
        self.site = Some(id);
    }

    /// Logs the read; an unset or empty variable is 0, any other value
    /// must parse as a decimal i64 (the real host also reads octal and hex).
    fn arith_get(&mut self, name: String) -> Option<i64> {
        self.log.push(format!("arith-get {name}"));
        let v = self.state.vars.get(&name).cloned().unwrap_or_default();
        if v.is_empty() {
            Some(0)
        } else {
            v.trim().parse().ok()
        }
    }

    fn arith_set(&mut self, name: String, value: i64) {
        self.log.push(format!("arith-set {name}={value}"));
        self.state.vars.insert(name, value.to_string());
    }

    fn arith_fail(&mut self, fault: wit::ArithFault) {
        self.log.push(format!("arith-fail {fault:?}"));
    }

    fn arith_text(&mut self, value: i64) -> u32 {
        self.pipes += 1;
        self.log
            .push(format!("arith-text {value} -> {}", self.pipes));
        self.bufs.insert(self.pipes, value.to_string());
        self.pipes
    }
}

fn engine() -> &'static wasmtime::Engine {
    static E: OnceLock<wasmtime::Engine> = OnceLock::new();
    E.get_or_init(|| {
        let mut cfg = wasmtime::Config::new();
        cfg.wasm_component_model(true);
        wasmtime::Engine::new(&cfg).unwrap()
    })
}

/// Compiles and runs a plan under the mock; returns the log and `run`'s result.
fn run(p: &Plan, script: &[(&str, &[u32])]) -> (Vec<String>, u32) {
    let (log, status, _) = run_out(p, script);
    (log, status)
}

/// [`run`], also returning the session stdout.
fn run_out(p: &Plan, script: &[(&str, &[u32])]) -> (Vec<String>, u32, String) {
    let (mut mock, status) = run_mock(p, script);
    (
        std::mem::take(&mut mock.log),
        status,
        std::mem::take(&mut mock.out),
    )
}

/// Compiles and runs a plan under the mock; returns the mock and the status.
fn run_mock(p: &Plan, script: &[(&str, &[u32])]) -> (Mock, u32) {
    let bytes = compile(p).unwrap_or_else(|e| panic!("compile: {e}"));
    let component = wasmtime::component::Component::new(engine(), &bytes).unwrap();
    let mut linker = wasmtime::component::Linker::<Mock>::new(engine());
    bindings::Plan::add_to_linker::<Mock, wasmtime::component::HasSelf<Mock>>(&mut linker, |s| s)
        .unwrap();
    let mut mock = Mock::default();
    for (name, sts) in script {
        mock.script
            .insert((*name).into(), sts.iter().copied().collect());
    }
    let mut store = wasmtime::Store::new(engine(), mock);
    let inst = bindings::Plan::instantiate(&mut store, &component, &linker).unwrap();
    let status = inst.call_run(&mut store).unwrap();
    let mock = store.into_data();
    assert!(
        mock.saved.is_empty(),
        "{} scopes left open",
        mock.saved.len()
    );
    (mock, status)
}

fn check(p: &Plan, script: &[(&str, &[u32])], want_log: &[&str], want_status: u32) {
    let (log, status) = run(p, script);
    assert_eq!(log, want_log, "call sequence");
    assert_eq!(status, want_status, "run() result");
}

// ---- behaviour --------------------------------------------------------------

#[test]
fn single_call() {
    check(
        &p_single(),
        &[],
        &["call echo hello <0 >0", "set-status 0"],
        0,
    );
}

#[test]
fn sequence() {
    check(
        &p_seq(),
        &[("echo", &[4, 0])],
        &[
            "call echo a <0 >0",
            "set-status 4",
            "call echo b <0 >0",
            "set-status 0",
        ],
        0,
    );
}

#[test]
fn and_ok_runs_second() {
    check(
        &p_and(),
        &[("test", &[0]), ("echo", &[5])],
        &[
            "call test a <0 >0",
            "set-status 0",
            "call echo b <0 >0",
            "set-status 5",
        ],
        5,
    );
}

#[test]
fn and_fail_skips_second() {
    check(
        &p_and(),
        &[("test", &[1])],
        &["call test a <0 >0", "set-status 1"],
        1,
    );
}

#[test]
fn or_ok_skips_second() {
    check(
        &p_or(),
        &[("test", &[0])],
        &["call test a <0 >0", "set-status 0"],
        0,
    );
}

#[test]
fn or_fail_runs_second() {
    check(
        &p_or(),
        &[("test", &[2])],
        &[
            "call test a <0 >0",
            "set-status 2",
            "call echo b <0 >0",
            "set-status 0",
        ],
        0,
    );
}

#[test]
fn not_inverts_zero_and_nonzero() {
    check(
        &p_not(),
        &[("test", &[0])],
        &["call test a <0 >0", "set-status 1"],
        1,
    );
    check(
        &p_not(),
        &[("test", &[7])],
        &["call test a <0 >0", "set-status 0"],
        0,
    );
}

#[test]
fn pipeline_three_stages_wiring() {
    check(
        &p_pipe3(),
        &[("wc", &[9])],
        &[
            "pipe -> 1",
            "pipe -> 2",
            "scope-push",
            "call cat f <0 >1",
            "scope-pop",
            "scope-push",
            "call sort <1 >2",
            "scope-pop",
            "scope-push",
            "call wc -l <2 >0",
            "scope-pop",
            "set-status 9",
        ],
        9,
    );
}

#[test]
fn exit_mid_script_stops_and_returns_n() {
    check(
        &p_exit(),
        &[("exit", &[256 + 3])],
        &["call echo a <0 >0", "set-status 0", "call exit 3 <0 >0"],
        3,
    );
}

#[test]
fn assignment_only() {
    check(
        &p_assign(),
        &[],
        &["set-var X=1", "set-var Y=$X", "set-status 0"],
        0,
    );
}

#[test]
fn for_loop_three_items() {
    check(
        &p_for(),
        &[("echo", &[0, 0, 6])],
        &[
            "expand-list a b c -> 1",
            "bind-item i 1 0",
            "call echo $i <0 >0",
            "set-status 0",
            "bind-item i 1 1",
            "call echo $i <0 >0",
            "set-status 0",
            "bind-item i 1 2",
            "call echo $i <0 >0",
            "set-status 6",
            "set-status 6",
        ],
        6,
    );
}

#[test]
fn while_loop_stops_after_two_iterations() {
    check(
        &p_while(),
        &[("test", &[0, 0, 1]), ("echo", &[0, 4])],
        &[
            "call test x <0 >0",
            "set-status 0",
            "call echo loop <0 >0",
            "set-status 0",
            "call test x <0 >0",
            "set-status 0",
            "call echo loop <0 >0",
            "set-status 4",
            "call test x <0 >0",
            "set-status 1",
            "set-status 4",
        ],
        4,
    );
}

#[test]
fn if_takes_the_first_branch_whose_condition_is_zero() {
    check(
        &p_if(),
        &[("test", &[0]), ("echo", &[0])],
        &[
            "call test a <0 >0",
            "set-status 0",
            "call echo one <0 >0",
            "set-status 0",
            "set-status 0",
        ],
        0,
    );
    check(
        &p_if(),
        &[("test", &[1, 0]), ("echo", &[5])],
        &[
            "call test a <0 >0",
            "set-status 1",
            "call test b <0 >0",
            "set-status 0",
            "call echo two <0 >0",
            "set-status 5",
            "set-status 5",
        ],
        5,
    );
}

#[test]
fn if_runs_else_when_no_condition_is_zero() {
    check(
        &p_if(),
        &[("test", &[1, 2]), ("echo", &[7])],
        &[
            "call test a <0 >0",
            "set-status 1",
            "call test b <0 >0",
            "set-status 2",
            "call echo three <0 >0",
            "set-status 7",
            "set-status 7",
        ],
        7,
    );
}

#[test]
fn if_with_no_branch_taken_and_no_else_is_status_zero() {
    check(
        &p_if_no_else(),
        &[("test", &[1])],
        &["call test a <0 >0", "set-status 1", "set-status 0"],
        0,
    );
}

#[test]
fn while_loop_never_runs_status_zero() {
    check(
        &p_while(),
        &[("test", &[1])],
        &["call test x <0 >0", "set-status 1", "set-status 0"],
        0,
    );
}

#[test]
fn until_loop_runs_until_success() {
    check(
        &p_until(),
        &[("test", &[1, 0])],
        &[
            "call test x <0 >0",
            "set-status 1",
            "call echo loop <0 >0",
            "set-status 0",
            "call test x <0 >0",
            "set-status 0",
            "set-status 0",
        ],
        0,
    );
}

#[test]
fn capture_echo_cat() {
    check(
        &p_capture(),
        &[],
        &[
            "pipe -> 1",
            "scope-push",
            "call cat f <0 >1",
            "set-status 0",
            "scope-pop",
            "call echo <cap1> <0 >0",
            "set-status 0",
        ],
        0,
    );
}

#[test]
fn redirect_list() {
    check(
        &p_redirects(),
        &[],
        &[
            "call cat <0 >0 0<[in]0 1>[out]0 1>>[$LOG]0 2>&[]1 0<&[]3 0<<[\"body\n\"]0",
            "set-status 0",
        ],
        0,
    );
}

#[test]
fn nested_capture_inside_pipeline_stage() {
    check(
        &p_nested_capture(),
        &[],
        &[
            "pipe -> 1",
            "scope-push",
            "call echo x <0 >1",
            "scope-pop",
            "scope-push",
            "pipe -> 2",
            "scope-push",
            "pipe -> 3",
            "scope-push",
            "call cat p <1 >3",
            "scope-pop",
            "scope-push",
            "call head -n1 <3 >2",
            "scope-pop",
            "set-status 0",
            "scope-pop",
            "call grep <cap2> <1 >0",
            "scope-pop",
            "set-status 0",
        ],
        0,
    );
}

#[test]
fn word_parts_quoted_var_glob() {
    check(
        &p_glob_parts(),
        &[],
        &["call ls \"a\"\"$X\"*.txt <0 >0", "set-status 0"],
        0,
    );
}

#[test]
fn captures_run_in_posix_order() {
    check(
        &p_capture_assign_redirect(),
        &[],
        &[
            "pipe -> 1",
            "scope-push",
            "call echo out <0 >1",
            "set-status 0",
            "scope-pop",
            "pipe -> 2",
            "scope-push",
            "call echo v <0 >2",
            "set-status 0",
            "scope-pop",
            "call cat <0 >0 X=<cap2> 1>[<cap1>]0",
            "set-status 0",
        ],
        0,
    );
}

#[test]
fn assignment_status_is_last_capture_status() {
    let p = plan(seq(vec![PStage::Call(Call {
        tool: None,
        argv: vec![],
        assignments: vec![("X".into(), cap(seq(vec![c("false")])))],
        redirects: vec![],
        span: Span::new(0, 1),
    })]));
    check(
        &p,
        &[("false", &[1])],
        &[
            "pipe -> 1",
            "scope-push",
            "call false <0 >1",
            "set-status 1",
            "scope-pop",
            "set-var X=<cap1>",
            "set-status 1",
        ],
        1,
    );
}

#[test]
fn exit_inside_loop_stops() {
    let p = plan(seq(vec![
        PStage::For {
            var: "i".into(),
            items: vec![lit("a"), lit("b")],
            body: seq(vec![c("exit 4")]),
        },
        c("echo after"),
    ]));
    check(
        &p,
        &[("exit", &[260])],
        &[
            "expand-list a b -> 1",
            "bind-item i 1 0",
            "call exit 4 <0 >0",
        ],
        4,
    );
}

// ---- subshell scopes (formerly KW-1..KW-4 in KNOWN.md) ------------------------

fn assign(name: &str, value: PWord) -> PStage {
    PStage::Call(Call {
        tool: None,
        argv: vec![],
        assignments: vec![(name.into(), value)],
        redirects: vec![],
        span: Span::new(0, 3),
    })
}

/// `X=1; echo $(X=2); echo $X`
fn p_sub_assign() -> Plan {
    plan(seq(vec![
        assign("X", lit("1")),
        PStage::Call(callw(vec![
            lit("echo"),
            cap(seq(vec![assign("X", lit("2"))])),
        ])),
        PStage::Call(callw(vec![lit("echo"), var("X")])),
    ]))
}

#[test]
fn subshell_capture_assignment_stays_in_capture() {
    let (log, status, out) = run_out(&p_sub_assign(), &[]);
    assert_eq!(out, "\n1\n");
    assert_eq!(status, 0);
    assert_eq!(
        log,
        [
            "set-var X=1",
            "set-status 0",
            "pipe -> 1",
            "scope-push",
            "set-var X=2",
            "set-status 0",
            "scope-pop",
            "call echo <cap1> <0 >0",
            "set-status 0",
            "call echo $X <0 >0",
            "set-status 0",
        ]
    );
}

/// `echo $(exit 3); echo after`
fn p_sub_exit() -> Plan {
    plan(seq(vec![
        PStage::Call(callw(vec![lit("echo"), cap(seq(vec![c("exit 3")]))])),
        c("echo after"),
    ]))
}

#[test]
fn subshell_exit_in_capture_ends_only_the_capture() {
    let (log, status, out) = run_out(&p_sub_exit(), &[]);
    assert_eq!(out, "\nafter\n");
    assert_eq!(status, 0);
    assert_eq!(
        log,
        [
            "pipe -> 1",
            "scope-push",
            "call exit 3 <0 >1",
            "scope-pop",
            "call echo <cap1> <0 >0",
            "set-status 0",
            "call echo after <0 >0",
            "set-status 0",
        ]
    );
}

#[test]
fn subshell_exit_status_is_the_substitution_status() {
    // X=$(exit 3); echo $?  prints 3
    let p = plan(seq(vec![
        assign("X", cap(seq(vec![c("exit 3")]))),
        PStage::Call(callw(vec![lit("echo"), var("?")])),
    ]));
    let (_, status, out) = run_out(&p, &[]);
    assert_eq!(out, "3\n");
    assert_eq!(status, 0);
}

#[test]
fn subshell_exit_inside_loop_inside_capture_ends_the_capture() {
    // echo $(for i in a b; do echo $i; exit 4; done); echo after
    let body = seq(vec![PStage::For {
        var: "i".into(),
        items: vec![lit("a"), lit("b")],
        body: seq(vec![
            PStage::Call(callw(vec![lit("echo"), var("i")])),
            c("exit 4"),
        ]),
    }]);
    let p = plan(seq(vec![
        PStage::Call(callw(vec![lit("echo"), cap(body)])),
        c("echo after"),
    ]));
    let (_, status, out) = run_out(&p, &[]);
    assert_eq!(out, "a\nafter\n");
    assert_eq!(status, 0);
}

#[test]
fn subshell_status_in_same_command_sees_status_before_capture() {
    // false; echo $? $(true)  sees 1
    let p = plan(seq(vec![
        c("false"),
        PStage::Call(callw(vec![
            lit("echo"),
            var("?"),
            cap(seq(vec![c("true")])),
        ])),
    ]));
    let (log, status, out) = run_out(&p, &[]);
    assert_eq!(out.split_whitespace().next(), Some("1"), "{out:?}");
    assert_eq!(status, 0);
    assert_eq!(
        log,
        [
            "call false <0 >0",
            "set-status 1",
            "pipe -> 1",
            "scope-push",
            "call true <0 >1",
            "set-status 0",
            "scope-pop",
            "call echo $? <cap1> <0 >0",
            "set-status 0",
        ]
    );
}

#[test]
fn subshell_pipeline_stage_assignment_does_not_persist() {
    // X=1 | true; echo $X  leaves X unset
    let p = plan(vec![
        PAndOr {
            first: pl(vec![assign("X", lit("1")), c("true")]),
            rest: vec![],
        },
        one(PStage::Call(callw(vec![lit("echo"), var("X")]))),
    ]);
    let (log, status, out) = run_out(&p, &[]);
    assert_eq!(out, "\n");
    assert_eq!(status, 0);
    assert_eq!(
        log,
        [
            "pipe -> 1",
            "scope-push",
            "set-var X=1",
            "scope-pop",
            "scope-push",
            "call true <1 >0",
            "scope-pop",
            "set-status 0",
            "call echo $X <0 >0",
            "set-status 0",
        ]
    );
}

/// `exit 3 | cat; echo after`
fn p_stage_exit() -> Plan {
    plan(vec![
        PAndOr {
            first: pl(vec![c("exit 3"), c("cat")]),
            rest: vec![],
        },
        one(c("echo after")),
    ])
}

#[test]
fn subshell_exit_in_pipeline_stage_ends_only_the_stage() {
    let (log, status, out) = run_out(&p_stage_exit(), &[]);
    assert_eq!(out, "after\n");
    assert_eq!(status, 0);
    assert_eq!(
        log,
        [
            "pipe -> 1",
            "scope-push",
            "call exit 3 <0 >1",
            "scope-pop",
            "scope-push",
            "call cat <1 >0",
            "scope-pop",
            "set-status 0",
            "call echo after <0 >0",
            "set-status 0",
        ]
    );
}

#[test]
fn subshell_exit_in_last_stage_is_the_pipeline_status() {
    // true | exit 4; echo $?  prints 4, and the plan goes on
    let p = plan(vec![
        PAndOr {
            first: pl(vec![c("true"), c("exit 4")]),
            rest: vec![],
        },
        one(PStage::Call(callw(vec![lit("echo"), var("?")]))),
    ]);
    let (_, status, out) = run_out(&p, &[]);
    assert_eq!(out, "4\n");
    assert_eq!(status, 0);
}

#[test]
fn exit_at_top_level_still_stops_the_plan() {
    // echo a; exit 3; echo b  with no scope open
    let (_, status, out) = run_out(&p_exit(), &[]);
    assert_eq!(out, "a\n");
    assert_eq!(status, 3);
}
#[test]
fn known_md_counts_are_pinned() {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("KNOWN.md")).unwrap();
    let count = |prefix: &str| text.lines().filter(|l| l.starts_with(prefix)).count();
    let header = |key: &str| -> usize {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .unwrap_or_else(|| panic!("KNOWN.md has no `{key}` line"))
            .trim()
            .parse()
            .unwrap()
    };
    // Pinned: a change in either direction must update this test, KNOWN.md
    // and the tables in lib.rs together.
    assert_eq!(KNOWN_WRONG.len(), 0);
    assert_eq!(DECLINED.len(), 13);
    assert_eq!(header("Known-wrong count:"), KNOWN_WRONG.len());
    assert_eq!(header("Declined count:"), DECLINED.len());
    assert_eq!(count("### KW-"), KNOWN_WRONG.len());
    assert_eq!(count("### KD-"), DECLINED.len());
    for (id, _) in KNOWN_WRONG.iter().chain(DECLINED) {
        assert!(text.contains(&format!("### {id}:")), "KNOWN.md lacks {id}");
    }
}

// ---- honesty: declines ------------------------------------------------------

fn declined(p: &Plan) -> CompileError {
    match compile(p) {
        Ok(_) => panic!("expected a decline"),
        Err(e) => e,
    }
}

fn assert_kc001(p: &Plan, construct: &str, span: Option<Span>) {
    let e = declined(p);
    assert_eq!(e.code, code::UNSUPPORTED, "{e}");
    assert_eq!(e.construct, construct, "{e}");
    assert_eq!(e.span, span, "{e}");
}

fn raw_call(
    tool: bool,
    argv: Vec<PWord>,
    asg: Vec<(String, PWord)>,
    redirects: Vec<PRedirect>,
) -> Plan {
    plan(seq(vec![PStage::Call(Call {
        tool: tool.then(|| Tool::Builtin("x".into())),
        argv,
        assignments: asg,
        redirects,
        span: Span::new(3, 9),
    })]))
}

const SPAN: Option<Span> = Some(Span { start: 3, end: 9 });

#[test]
fn kd1_empty_pipeline() {
    assert_kc001(
        &plan(vec![PAndOr {
            first: pl(vec![]),
            rest: vec![],
        }]),
        "pipeline",
        None,
    );
}

#[test]
fn kd2_empty_argv() {
    assert_kc001(&raw_call(true, vec![], vec![], vec![]), "call", SPAN);
}

#[test]
fn kd3_dynamic_command_name() {
    assert_kc001(
        &raw_call(true, vec![var("CMD")], vec![], vec![]),
        "call",
        SPAN,
    );
}

#[test]
fn kd4_no_tool_with_argv() {
    assert_kc001(
        &raw_call(false, vec![lit("echo")], vec![], vec![]),
        "call",
        SPAN,
    );
}

#[test]
fn kd5_no_tool_no_assignments() {
    assert_kc001(&raw_call(false, vec![], vec![], vec![]), "call", SPAN);
}

/// A redirect with no tool and no assignments stays KD-5: the check stage
/// lowers a redirect-only `> f` to the `:` built-in, so this plan is malformed.
#[test]
fn kd5_redirect_without_tool_or_assignments() {
    let r = PRedirect {
        fd: 1,
        op: RedirectOp::Write,
        target: PRedirectTarget::Word { word: lit("f") },
    };
    assert_kc001(&raw_call(false, vec![], vec![], vec![r]), "call", SPAN);
}

/// KC-R23 (was KD-6): `X=1 > f` compiles; the assignment persists and `:`
/// performs the redirect, with no assignments of its own.
#[test]
fn assign_with_redirect_persists_then_calls_colon() {
    let r = PRedirect {
        fd: 1,
        op: RedirectOp::Write,
        target: PRedirectTarget::Word { word: lit("f") },
    };
    let p = raw_call(false, vec![], vec![("X".into(), lit("1"))], vec![r]);
    assert!(compile_report(&p).unwrap().rules_fired.contains(&"KC-R23"));
    check(
        &p,
        &[],
        &["set-var X=1", "call : <0 >0 1>[f]0", "set-status 0"],
        0,
    );
}

#[test]
fn assign_redirect_order_and_persistence() {
    let (log, status, out) = run_out(&p_assign_redirect(), &[]);
    assert_eq!(
        log,
        [
            "pipe -> 1",
            "scope-push",
            "call echo out <0 >1",
            "set-status 0",
            "scope-pop",
            "pipe -> 2",
            "scope-push",
            "call echo v <0 >2",
            "set-status 0",
            "scope-pop",
            "set-var X=1",
            "set-var Y=<cap2>",
            "call : <0 >0 1>[<cap1>]0",
            "set-status 0",
            "call echo $X$Y <0 >0",
            "set-status 0",
        ]
    );
    assert_eq!(out, "1v\n");
    assert_eq!(status, 0);
}

/// A failed redirect (`X=1 > /`): the status is `:`'s non-zero status and
/// the assignment still holds.
#[test]
fn assign_redirect_failure_keeps_the_variable() {
    let (_, status, out) = run_out(&p_assign_redirect(), &[(":", &[2])]);
    assert_eq!(out, "1v\n");
    // The plan's status is the last command's (echo); `:`'s 2 is `$?` before it.
    assert_eq!(status, 0);
    let p = plan(seq(vec![
        p_assign_redirect().body[0].first.stages[0].clone(),
        PStage::Call(callw(vec![lit("echo"), var("?"), var("X")])),
    ]));
    let (_, _, out) = run_out(&p, &[(":", &[2])]);
    assert_eq!(out, "2 1\n");
}

#[test]
fn kd7_redirect_target_kind_mismatch() {
    let bad = [
        (RedirectOp::Write, PRedirectTarget::Fd { fd: 1 }),
        (RedirectOp::DupOut, PRedirectTarget::Word { word: lit("f") }),
        (
            RedirectOp::Heredoc,
            PRedirectTarget::Word { word: lit("f") },
        ),
        (
            RedirectOp::Read,
            PRedirectTarget::Heredoc { body: lit("b") },
        ),
    ];
    for (op, target) in bad {
        let r = PRedirect { fd: 1, op, target };
        assert_kc001(
            &raw_call(true, vec![lit("cat")], vec![], vec![r]),
            "redirect",
            SPAN,
        );
    }
}

#[test]
fn kd8_while_empty_condition() {
    let p = plan(seq(vec![PStage::While {
        until: false,
        condition: vec![],
        body: seq(vec![c("true")]),
    }]));
    assert_kc001(&p, "while", None);
}

#[test]
fn kd11_case_without_pattern_or_with_capture_pattern() {
    let p = plan(seq(vec![PStage::Case {
        word: lit("x"),
        clauses: vec![PCaseClause {
            patterns: vec![],
            body: seq(vec![c("true")]),
        }],
    }]));
    assert_kc001(&p, "case", None);
}

#[test]
fn kd10_brace_empty_body() {
    let p = plan(seq(vec![PStage::Brace { body: vec![] }]));
    assert_kc001(&p, "brace-group", None);
}

#[test]
fn kd9_if_empty_condition() {
    let p = plan(seq(vec![PStage::If {
        branches: vec![],
        else_body: Some(seq(vec![c("true")])),
    }]));
    assert_kc001(&p, "if", None);
    let p = plan(seq(vec![PStage::If {
        branches: vec![
            kapsel_plan::PIfBranch {
                condition: seq(vec![c("true")]),
                body: seq(vec![c("true")]),
            },
            kapsel_plan::PIfBranch {
                condition: vec![],
                body: seq(vec![c("true")]),
            },
        ],
        else_body: None,
    }]));
    assert_kc001(&p, "if", None);
}

#[test]
fn decline_inside_capture_carries_enclosing_span() {
    let bad_inner = raw_call(true, vec![var("CMD")], vec![], vec![]).body;
    let mut outer = callw(vec![lit("echo"), cap(bad_inner)]);
    outer.span = Span::new(20, 30);
    // The inner call has its own span; the decline names it.
    assert_kc001(&plan(seq(vec![PStage::Call(outer)])), "call", SPAN);
}

#[test]
fn kc002_wrong_schema() {
    let mut p = p_single();
    p.schema = "kapsel.plan.v9".into();
    let e = declined(&p);
    assert_eq!(e.code, code::SCHEMA);
}

#[test]
fn kc003_list_too_long() {
    let limit = kapsel_compile::layout::MAX_LIST as usize;
    let at_limit = (0..limit).map(|_| lit("x"));
    let ok = callw(
        std::iter::once(lit("echo"))
            .chain(at_limit.clone().skip(1))
            .collect(),
    );
    assert!(
        compile(&plan(seq(vec![PStage::Call(ok)]))).is_ok(),
        "a list of exactly the limit compiles"
    );
    let long = callw(std::iter::once(lit("echo")).chain(at_limit).collect());
    let e = declined(&plan(seq(vec![PStage::Call(long)])));
    assert_eq!(e.code, code::LIMIT, "{e}");
    assert!(e.message.contains("65537"), "{e}");
}

#[test]
fn kc003_too_many_locals() {
    // 50_002 stages need 50_001 pipe locals plus the status local.
    let stages = (0..50_002).map(|_| c("true")).collect();
    let e = declined(&plan(vec![PAndOr {
        first: pl(stages),
        rest: vec![],
    }]));
    assert_eq!(e.code, code::LIMIT, "{e}");
}

#[test]
fn kc900_validator_rejects_component_of_another_plan() {
    let other = compile(&p_seq()).unwrap();
    let e = kapsel_compile::validate(&p_single(), &other).unwrap_err();
    assert_eq!(e.code, code::VALIDATOR, "{e}");
    // Same control shape, different argv: the data-segment check catches it.
    let other = compile(&plan(seq(vec![c("echo goodbye")]))).unwrap();
    let e = kapsel_compile::validate(&p_single(), &other).unwrap_err();
    assert_eq!(e.code, code::VALIDATOR, "{e}");
    assert!(e.message.contains("goodbye"), "{e}");
    // Same calls, different pipe wiring.
    let swapped = plan(vec![PAndOr {
        first: pl(vec![c("cat f"), c("sort"), c("wc -l")]),
        rest: vec![],
    }]);
    let mut wrong = swapped.clone();
    wrong.body[0].first.stages.swap(1, 2);
    let e = kapsel_compile::validate(&swapped, &compile(&wrong).unwrap()).unwrap_err();
    assert_eq!(e.code, code::VALIDATOR, "{e}");
    // Garbage bytes.
    let e = kapsel_compile::validate(&p_single(), b"\0asm garbage").unwrap_err();
    assert_eq!(e.code, code::VALIDATOR, "{e}");
}

#[test]
fn kc900_validator_rejects_wrong_and_or_shape() {
    // `a && b` compiled, checked against `a; b`: the If/End structure differs.
    let e = kapsel_compile::validate(
        &plan(seq(vec![c("test a"), c("echo b")])),
        &compile(&p_and()).unwrap(),
    )
    .unwrap_err();
    assert_eq!(e.code, code::VALIDATOR, "{e}");
}

// ---- determinism and validity -----------------------------------------------

#[test]
fn determinism_same_plan_same_bytes() {
    for (name, p) in all_plans() {
        let a = compile(&p).unwrap_or_else(|e| panic!("{name}: {e}"));
        let b = compile(&p.clone()).unwrap();
        assert_eq!(a, b, "{name}: two compiles differ");
    }
}

#[test]
fn validity_imports_only_host_exports_only_run() {
    for (name, p) in all_plans() {
        let bytes = compile(&p).unwrap();
        let mut features = wasmparser::WasmFeatures::default();
        features.insert(wasmparser::WasmFeatures::COMPONENT_MODEL);
        wasmparser::Validator::new_with_features(features)
            .validate_all(&bytes)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let wit_component::DecodedWasm::Component(resolve, world) =
            wit_component::decode(&bytes).unwrap()
        else {
            panic!("{name}: not a component")
        };
        let w = &resolve.worlds[world];
        let imports: Vec<String> = w
            .imports
            .keys()
            .map(|k| resolve.name_world_key(k))
            .collect();
        let exports: Vec<String> = w
            .exports
            .keys()
            .map(|k| resolve.name_world_key(k))
            .collect();
        assert_eq!(imports, ["kapsel:shell/host@0.1.0"], "{name}");
        assert_eq!(exports, ["run"], "{name}");
    }
}

#[test]
fn no_cabi_realloc_exported() {
    let core = kapsel_compile::compile_core(&p_pipe3()).unwrap();
    for p in wasmparser::Parser::new(0).parse_all(&core) {
        if let wasmparser::Payload::ExportSection(r) = p.unwrap() {
            let names: Vec<_> = r.into_iter().map(|e| e.unwrap().name.to_owned()).collect();
            assert_eq!(names, ["memory", "run"]);
        }
    }
}

#[test]
fn component_size_three_stage_pipeline() {
    let n = compile(&p_pipe3()).unwrap().len();
    eprintln!("3-stage pipeline component: {n} bytes");
    assert!(n < 64 * 1024, "{n} bytes");
}

// ---- rule coverage ----------------------------------------------------------

/// Each rule id → the named plan that exercises it (and the behaviour test
/// that runs that plan).
const RULE_TESTS: &[(&str, &str)] = &[
    ("KC-R01", "seq"),
    ("KC-R02", "and"),
    ("KC-R03", "or"),
    ("KC-R04", "single"),
    ("KC-R05", "pipe3"),
    ("KC-R06", "not"),
    ("KC-R07", "single"),
    ("KC-R08", "assign"),
    ("KC-R09", "for"),
    ("KC-R10", "while"),
    ("KC-R11", "until"),
    ("KC-R12", "capture"),
    ("KC-R13", "redirects"),
    ("KC-R14", "redirects"),
    ("KC-R15", "redirects"),
    ("KC-R16", "single"),
    ("KC-R17", "glob_parts"),
    ("KC-R18", "glob_parts"),
    ("KC-R19", "pipe3"),
    ("KC-R20", "sub_exit"),
    ("KC-R21", "exit"),
    ("KC-R22", "single"),
    ("KC-R23", "assign_redirect"),
    ("KC-R24", "if"),
    ("KC-R25", "brace"),
    ("KC-R26", "case"),
    ("KC-R27", "param"),
    ("KC-R28", "arith"),
];

#[test]
fn every_rule_has_a_test_that_fires_it() {
    let plans: BTreeMap<_, _> = all_plans().into_iter().collect();
    for r in RULES {
        let Some((_, name)) = RULE_TESTS.iter().find(|(id, _)| *id == r.id) else {
            panic!("rule {} ({}) has no test", r.id, r.name)
        };
        let fired = compile_report(&plans[name]).unwrap().rules_fired;
        assert!(
            fired.contains(&r.id),
            "plan `{name}` does not fire {} ({}): {fired:?}",
            r.id,
            r.name
        );
    }
    assert_eq!(
        RULE_TESTS.len(),
        RULES.len(),
        "RULE_TESTS names a rule that is not in RULES"
    );
}

// ---- frozen byte fixtures ---------------------------------------------------

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/kapsel/compile")
}

#[test]
fn frozen_fixtures_match_committed_sha256() {
    use sha2::Digest;
    let bless = std::env::var("KAPSEL_BLESS").is_ok_and(|v| v == "1");
    let mut paths: Vec<_> = std::fs::read_dir(fixture_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".plan.json"))
        .collect();
    paths.sort();
    assert!(
        paths.len() >= 8,
        "expected at least 8 fixtures, found {}",
        paths.len()
    );
    let mut failures = Vec::new();
    for path in paths {
        let p: Plan = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let bytes = compile(&p).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let got = format!("{:x}\n", sha2::Sha256::digest(&bytes));
        let sha_path = PathBuf::from(path.to_string_lossy().replace(".plan.json", ".sha256"));
        if bless {
            std::fs::write(&sha_path, &got).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(&sha_path).unwrap_or_default();
        if want != got {
            failures.push(format!(
                "{}: committed {}, compiled {}",
                path.display(),
                want.trim(),
                got.trim()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "byte change (bless with KAPSEL_BLESS=1):\n{}",
        failures.join("\n")
    );
}

/// Writes the fixture plans; run once with `--ignored` when adding fixtures.
#[test]
#[ignore]
fn write_fixture_plans() {
    for (name, p) in all_plans() {
        if name == "empty" {
            continue;
        }
        let path = fixture_dir().join(format!("{name}.plan.json"));
        std::fs::write(path, serde_json::to_string_pretty(&p).unwrap() + "\n").unwrap();
    }
}

// ---- cache key: bytes depend only on the normalized plan --------------------

/// Gives every call a distinct span, sets a source hash and adds a warning.
fn decorate(mut p: Plan) -> Plan {
    fn word(w: &mut PWord, n: &mut u32) {
        for part in &mut w.parts {
            if let PPart::Capture { body, .. } = part {
                body.iter_mut().for_each(|a| and_or(a, n));
            }
        }
    }
    fn and_or(a: &mut PAndOr, n: &mut u32) {
        pipeline(&mut a.first, n);
        for (_, p) in &mut a.rest {
            pipeline(p, n);
        }
    }
    fn pipeline(p: &mut PPipeline, n: &mut u32) {
        for s in &mut p.stages {
            match s {
                PStage::Call(c) => {
                    *n += 7;
                    c.span = Span::new(*n, *n + 5);
                    c.argv.iter_mut().for_each(|w| word(w, n));
                    c.assignments.iter_mut().for_each(|(_, w)| word(w, n));
                    for r in &mut c.redirects {
                        if let PRedirectTarget::Word { word: w } = &mut r.target {
                            word(w, n);
                        }
                    }
                }
                PStage::For { items, body, .. } => {
                    items.iter_mut().for_each(|w| word(w, n));
                    body.iter_mut().for_each(|a| and_or(a, n));
                }
                PStage::While {
                    condition, body, ..
                } => condition
                    .iter_mut()
                    .chain(body.iter_mut())
                    .for_each(|a| and_or(a, n)),
                PStage::If {
                    branches,
                    else_body,
                } => {
                    for b in branches {
                        b.condition
                            .iter_mut()
                            .chain(b.body.iter_mut())
                            .for_each(|a| and_or(a, n));
                    }
                    if let Some(e) = else_body {
                        e.iter_mut().for_each(|a| and_or(a, n));
                    }
                }
                PStage::Brace { body } => body.iter_mut().for_each(|a| and_or(a, n)),
                PStage::Case { word: w, clauses } => {
                    word(w, n);
                    for c in clauses {
                        c.body.iter_mut().for_each(|a| and_or(a, n));
                    }
                }
            }
        }
    }
    let mut n = 100;
    p.body.iter_mut().for_each(|a| and_or(a, &mut n));
    p.source_sha256 = "ab".repeat(32);
    p.warnings.push(kapsel_plan::Finding {
        rule: "KS-R002".into(),
        severity: kapsel_plan::Severity::Warn,
        message: "a warning".into(),
        span: Span::new(1, 2),
        excerpt: "2>/dev/null".into(),
        help: Some("handle the failure".into()),
        notes: vec![],
        related: vec![],
    });
    p
}

#[test]
fn bytes_equal_compile_of_normalized_plan() {
    for (name, p) in all_plans() {
        let a = compile(&p).unwrap();
        assert_eq!(
            a,
            compile(&p.normalized()).unwrap(),
            "{name}: differs from normalized"
        );
        let d = decorate(p.clone());
        assert_ne!(d, p, "{name}: decorate changed nothing");
        assert_eq!(
            d.normalized(),
            p.normalized(),
            "{name}: decorate changed more than spans"
        );
        assert_eq!(
            compile(&d).unwrap(),
            a,
            "{name}: spans/source/warnings reached the module"
        );
    }
}

#[test]
fn grants_are_never_compiled_in() {
    let mut p = p_redirects();
    p.grants.write = vec!["secret-path".into()];
    p.grants.read = vec!["secret-read".into()];
    p.grants.dynamic = true;
    let bytes = compile(&p).unwrap();
    for needle in [&b"secret-path"[..], b"secret-read"] {
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle),
            "grant text in module"
        );
    }
    let mut no_grants = p.clone();
    no_grants.grants = Grants::default();
    assert_eq!(
        bytes,
        compile(&no_grants).unwrap(),
        "grants changed the module"
    );
}

// ---- call sites (REQ-KS-060) --------------------------------------------------

/// Every `call` is preceded by `site(id)`, and `id` indexes the command in
/// `Plan::commands()` (the pre-order walk the CLI uses to find the span):
/// the called argv[0] is that command's argv[0]. Covers captures (a command
/// numbered before the bodies in its words), loops and pipelines.
#[test]
fn every_call_names_its_command_by_pre_order_index() {
    let mut checked = 0;
    for (name, p) in all_plans() {
        let commands = p.commands();
        // Loops stop after two bodies.
        let script: &[(&str, &[u32])] = match name {
            "while" => &[("test", &[0, 0, 1])],
            "until" => &[("test", &[1, 1, 0])],
            _ => &[],
        };
        let (mock, _) = run_mock(&p, script);
        for (site, argv0) in &mock.sites {
            let id = site.unwrap_or_else(|| panic!("{name}: call {argv0} has no site"));
            let c = commands
                .get(id as usize)
                .unwrap_or_else(|| panic!("{name}: site {id} out of range"));
            // `X=1 > f` has no argv; its call is `:` (KC-R23).
            let want = match c.argv.first() {
                Some(w) => w.as_literal().unwrap_or_default(),
                None => ":".to_string(),
            };
            assert!(
                argv0.trim_matches('"') == want,
                "{name}: site {id} names `{want}`, the call is `{argv0}`"
            );
            checked += 1;
        }
    }
    assert!(checked > 30, "only {checked} calls checked");
}

/// The same plan gives the same ids whatever its spans: the normalized plan
/// compiles to the same bytes as the original.
#[test]
fn site_ids_do_not_depend_on_spans() {
    for (name, p) in all_plans() {
        assert_eq!(
            compile(&p).unwrap(),
            compile(&p.normalized()).unwrap(),
            "{name}"
        );
    }
}

#[test]
fn brace_group_status_is_its_last_command() {
    // `test a` fails, `echo one` gives 0: the group is 0, so `echo two` is
    // skipped. The second group runs as a pipeline stage: its `exit 4` ends
    // only the stage, and `cat` gives the pipeline's status.
    check(
        &p_brace(),
        &[
            ("test", &[1]),
            ("echo", &[0, 0]),
            ("exit", &[260]),
            ("cat", &[0]),
        ],
        &[
            "call test a <0 >0",
            "set-status 1",
            "call echo one <0 >0",
            "set-status 0",
            "set-status 0",
            "pipe -> 1",
            "scope-push",
            "call echo x <0 >1",
            "set-status 0",
            "call exit 4 <0 >1",
            "scope-pop",
            "scope-push",
            "call cat <1 >0",
            "scope-pop",
            "set-status 0",
        ],
        0,
    );
}

#[test]
fn case_runs_the_first_matching_clause() {
    // The first clause matches: its body's status stands.
    check(
        &p_case(),
        &[("case-match", &[1]), ("echo", &[3])],
        &[
            "case-match $x [a|b]",
            "call echo ab <0 >0",
            "set-status 3",
            "set-status 3",
        ],
        3,
    );
    // The second clause matches and its body is empty: status 0.
    check(
        &p_case(),
        &[("case-match", &[0, 1])],
        &["case-match $x [a|b]", "case-match $x [c]", "set-status 0"],
        0,
    );
}

#[test]
fn param_results_reach_the_call_and_a_failed_check_exits_two() {
    // Every operator succeeds: each result is a captured part of its word,
    // computed right before the call that uses it.
    check(
        &p_param(),
        &[],
        &[
            "param a ParamOp::Default [x]",
            "call echo <cap1> <0 >0",
            "set-status 0",
            "pipe -> 2",
            "scope-push",
            "param b ParamOp::Error [m]",
            "call echo <cap3> <0 >2",
            "set-status 0",
            "scope-pop",
            "set-var y=<cap2>",
            "set-status 0",
            "call echo $y <0 >0",
            "set-status 0",
            "pipe -> 4",
            "scope-push",
            "param c ParamOp::Error []",
            "call echo <cap5> <0 >4",
            "scope-pop",
            "scope-push",
            "call cat <4 >0",
            "scope-pop",
            "set-status 0",
        ],
        0,
    );
    // `${b:?m}` fails inside `$(...)`: only that subshell ends, with status
    // 2, which `y=$(...)` takes as its own (POSIX 2.9.1); the plan goes on.
    let (log, status) = run(&p_param(), &[("param", &[1, 0])]);
    assert_eq!(status, 0);
    assert_eq!(
        log[5..9],
        [
            "param b ParamOp::Error [m]",
            "scope-pop",
            "set-var y=<cap2>",
            "set-status 2"
        ]
    );
    // `${c:?}` fails in a pipeline stage: only the stage ends; the
    // pipeline's status is the last stage's (`cat`, 0).
    let (log, status) = run(&p_param(), &[("param", &[1, 1, 0])]);
    assert_eq!(status, 0);
    assert_eq!(log[15..17], ["param c ParamOp::Error []", "scope-pop"]);
    assert_eq!(log.last().map(String::as_str), Some("set-status 0"));
    // A 0 handle with no scope open ends the plan with status 2.
    check(
        &p_param(),
        &[("param", &[0])],
        &["param a ParamOp::Default [x]"],
        2,
    );
}

#[test]
fn case_with_no_match_is_status_zero() {
    let p = plan(seq(vec![
        c("false"),
        PStage::Case {
            word: lit("x"),
            clauses: vec![PCaseClause {
                patterns: vec![lit("y")],
                body: seq(vec![c("echo y")]),
            }],
        },
    ]));
    check(
        &p,
        &[("case-match", &[0])],
        &[
            "call false <0 >0",
            "set-status 1",
            "case-match x [y]",
            "set-status 0",
        ],
        0,
    );
}

// ---- `$(( ))` (KC-R28) --------------------------------------------------------

/// Every operator's value reaches the call as dash computes it (the numbers
/// are dash 0.5's output for the same script); a zero divisor inside `$(...)`
/// ends only that subshell; a shift count of 64 ends the plan with status 2.
#[test]
fn arith_values_match_dash_and_errors_exit_two() {
    let (mock, status) = run_mock(&p_arith_dash(), &[]);
    assert_eq!(
        mock.out, "-10 -16 -39 -4 -1 -104 -2 1 1 0 0 0 1 3 -16 -13\n13 0 12 -13 0 1 4\n-26 -27\n\n",
        "{:#?}",
        mock.log
    );
    assert_eq!(status, 2, "{:#?}", mock.log);
    let has = |s: &str| mock.log.iter().any(|l| l == s);
    assert!(
        has("arith-fail ArithFault::DivisionByZero"),
        "{:#?}",
        mock.log
    );
    assert!(has("arith-fail ArithFault::ShiftRange"), "{:#?}", mock.log);
    assert!(
        has("arith-set n=-26") && has("arith-set n=-27"),
        "{:#?}",
        mock.log
    );
    assert!(
        !mock.log.iter().any(|l| l.contains("never")),
        "{:#?}",
        mock.log
    );
}

/// The proof fixture's constant expressions give dash's values (`12 1`); its
/// `x / y` with x and y unset divides by zero and ends the plan with 2.
#[test]
fn arith_proof_fixture_values() {
    let (mock, status) = run_mock(&p_arith(), &[]);
    assert_eq!(
        (status, mock.out.as_str()),
        (2, "12 1\n"),
        "{:#?}",
        mock.log
    );
}

/// `&&`, `||` and `?:` evaluate only the operand that decides: the untaken
/// side's reads, assignments and errors never happen.
#[test]
fn arith_short_circuit_skips_the_other_operand() {
    let p = plan(seq(vec![PStage::Call(callw(vec![
        lit("echo"),
        ar(bin(AO::And, num(0), asg("w", None, num(1)))),
        ar(bin(AO::Or, num(2), bin(AO::Div, num(1), num(0)))),
        ar(Arith::Cond {
            cond: Box::new(num(0)),
            then: Box::new(asg("w", None, num(3))),
            other: Box::new(av("u")),
        }),
    ]))]));
    let (mock, status) = run_mock(&p, &[]);
    assert_eq!(
        (status, mock.out.as_str()),
        (0, "0 1 0\n"),
        "{:#?}",
        mock.log
    );
    assert!(
        !mock
            .log
            .iter()
            .any(|l| l.starts_with("arith-set") || l.starts_with("arith-fail")),
        "{:#?}",
        mock.log
    );
    assert!(
        mock.log.contains(&"arith-get u".to_string()),
        "{:#?}",
        mock.log
    );
}

/// A variable that is not a number: `arith-get` gives none, the plan exits 2
/// before the call.
#[test]
fn arith_not_a_number_exits_two() {
    let p = plan(seq(vec![
        set("v", lit("abc")),
        PStage::Call(callw(vec![lit("echo"), ar(bin(AO::Add, av("v"), num(1)))])),
    ]));
    let (mock, status) = run_mock(&p, &[]);
    assert_eq!((status, mock.out.as_str()), (2, ""), "{:#?}", mock.log);
}

/// INT64_MIN / -1 and % -1 stop with status 2 (owner decision 2026-12-04);
/// the neighbours compute.
#[test]
fn arith_division_overflow_exits_two() {
    for op in [AO::Div, AO::Rem] {
        let p = plan(seq(vec![PStage::Call(callw(vec![
            lit("echo"),
            ar(bin(op, num(i64::MIN), num(-1))),
        ]))]));
        let (mock, status) = run_mock(&p, &[]);
        assert_eq!(status, 2, "{op:?}");
        assert!(
            mock.log
                .contains(&"arith-fail ArithFault::DivisionOverflow".to_string())
        );
    }
    let p = plan(seq(vec![PStage::Call(callw(vec![
        lit("echo"),
        ar(bin(AO::Div, num(i64::MIN), num(1))),
        ar(bin(AO::Rem, num(i64::MIN), num(1))),
        ar(bin(AO::Div, num(i64::MIN + 1), num(-1))),
        ar(bin(AO::Shl, num(1), num(63))),
        ar(bin(AO::Shr, num(-8), num(1))),
    ]))]));
    let (mock, status) = run_mock(&p, &[]);
    assert_eq!(
        (status, mock.out.as_str()),
        (
            0,
            "-9223372036854775808 0 9223372036854775807 -9223372036854775808 -4\n"
        )
    );
    // A negative shift count is outside 0..=63.
    let p = plan(seq(vec![PStage::Call(callw(vec![
        lit("echo"),
        ar(bin(AO::Shl, num(1), num(-1))),
    ]))]));
    assert_eq!(run_mock(&p, &[]).1, 2);
}

/// A plan with no `$(( ))` imports none of the arithmetic functions and
/// declares no i64 locals.
#[test]
fn arith_imports_only_when_used() {
    let names = |p: &Plan| -> Vec<String> {
        let core = kapsel_compile::compile_core(p).unwrap();
        let mut v = Vec::new();
        for pl in wasmparser::Parser::new(0).parse_all(&core) {
            if let wasmparser::Payload::ImportSection(r) = pl.unwrap() {
                for i in r.into_imports() {
                    v.push(i.unwrap().name.to_owned());
                }
            }
        }
        v
    };
    for (name, p) in all_plans() {
        let n = names(&p);
        let uses = name == "arith";
        for f in ["arith-get", "arith-set", "arith-fail", "arith-text"] {
            assert_eq!(n.iter().any(|x| x == f), uses, "{name}: {f} in {n:?}");
        }
    }
}

#[test]
fn kd12_arith_too_deep_or_misplaced_operator() {
    let mut deep = num(1);
    for _ in 0..64 {
        deep = un(AO::Neg, deep);
    }
    let echo = |e: Arith| plan(seq(vec![PStage::Call(callw(vec![lit("echo"), ar(e)]))]));
    assert_kc001(&echo(deep.clone()), "arithmetic", None);
    // 64 levels is the limit itself and compiles.
    let Arith::Unary { arg, .. } = deep else {
        unreachable!()
    };
    compile(&echo(*arg)).unwrap();
    assert_kc001(&echo(un(AO::Mul, num(1))), "arithmetic", None);
    assert_kc001(&echo(bin(AO::Neg, num(1), num(2))), "arithmetic", None);
    assert_kc001(&echo(asg("x", Some(AO::And), num(1))), "arithmetic", None);
    assert_kc001(&echo(asg("x", Some(AO::Lt), num(1))), "arithmetic", None);
}

/// A component whose range or overflow check was changed no longer matches
/// its plan: the checks' conditions are part of the validator's skeleton.
#[test]
fn kc900_validator_rejects_wrong_arith_checks() {
    let p = plan(seq(vec![PStage::Call(callw(vec![
        lit("echo"),
        ar(bin(AO::Shl, av("a"), av("b"))),
        ar(bin(AO::Div, av("a"), av("b"))),
    ]))]));
    let good = compile(&p).unwrap();
    kapsel_compile::validate(&p, &good).unwrap();
    let patch = |from: &[u8], to: &[u8]| -> Vec<u8> {
        let at = good
            .windows(from.len())
            .position(|w| w == from)
            .unwrap_or_else(|| panic!("{from:x?} not in the component"));
        assert!(
            good[at + 1..].windows(from.len()).all(|w| w != from),
            "{from:x?} occurs twice"
        );
        let mut b = good.clone();
        b[at..at + from.len()].copy_from_slice(to);
        b
    };
    // i64.const 64; i64.ge_u  ->  i64.const 65; i64.ge_u
    let bad = patch(&[0x42, 0xc0, 0x00, 0x5a], &[0x42, 0xc1, 0x00, 0x5a]);
    let e = kapsel_compile::validate(&p, &bad).unwrap_err();
    assert_eq!(e.code, code::VALIDATOR, "{e}");
    // i64.ge_u -> i64.gt_u
    let bad = patch(&[0x42, 0xc0, 0x00, 0x5a], &[0x42, 0xc0, 0x00, 0x56]);
    let e = kapsel_compile::validate(&p, &bad).unwrap_err();
    assert_eq!(e.code, code::VALIDATOR, "{e}");
    // i64.const INT64_MIN -> INT64_MIN + 1
    let mut min = vec![0x42];
    min.extend([0x80; 9]);
    min.push(0x7f);
    let mut min1 = min.clone();
    min1[1] = 0x81;
    let bad = patch(&min, &min1);
    let e = kapsel_compile::validate(&p, &bad).unwrap_err();
    assert_eq!(e.code, code::VALIDATOR, "{e}");
}

/// The byte offset of the first `i32.const 2` after each call to host
/// import `import` in the core module of `component`.
fn const_two_after(component: &[u8], import: &str) -> Vec<usize> {
    use wasmparser::{Operator, Parser, Payload, TypeRef};
    let mut names = Vec::new();
    let mut out = Vec::new();
    for p in Parser::new(0).parse_all(component) {
        match p.unwrap() {
            Payload::ImportSection(r) => {
                for i in r.into_imports() {
                    let i = i.unwrap();
                    if let TypeRef::Func(_) = i.ty {
                        names.push(i.name.to_string());
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                let mut ops = body.get_operators_reader().unwrap();
                let mut after = false;
                while !ops.eof() {
                    let (op, at) = ops.read_with_offset().unwrap();
                    match op {
                        Operator::Call { function_index } => {
                            after = names.get(function_index as usize).map(String::as_str)
                                == Some(import);
                        }
                        Operator::I32Const { value: 2 } if after => {
                            out.push(at as usize);
                            after = false;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// A component whose `${a:?}` error path (KC-R27) or `$(( ))` error path
/// (KC-R28) exits with 1 instead of 2 no longer matches its plan: the
/// validator records the status of every exit (#166). The `exit` call's own
/// status (KC-R21) stays traced.
#[test]
fn kc900_validator_rejects_wrong_error_exit_status() {
    use kapsel_plan::ParamOp;
    let p = plan(seq(vec![
        PStage::Call(callw(vec![
            lit("echo"),
            param("a", ParamOp::Error, lit("m")),
            ar(bin(AO::Div, num(1), av("b"))),
        ])),
        PStage::Call(callw(vec![lit("exit"), lit("3")])),
    ]));
    let good = compile(&p).unwrap();
    kapsel_compile::validate(&p, &good).unwrap();
    for import in ["param", "arith-fail"] {
        let at = const_two_after(&good, import);
        assert!(!at.is_empty(), "no i32.const 2 after {import}");
        for at in at {
            assert_eq!(good[at..at + 2], [0x41, 0x02], "{import} at {at}");
            let mut bad = good.clone();
            bad[at + 1] = 0x01;
            let e = kapsel_compile::validate(&p, &bad).unwrap_err();
            assert_eq!(e.code, code::VALIDATOR, "{import} at {at}: {e}");
            assert!(
                e.to_string().contains("Return(\"1\")"),
                "{import} at {at}: {e}"
            );
        }
    }
}

fn read_leb(b: &[u8], at: &mut usize) -> u32 {
    let (mut v, mut shift) = (0u32, 0);
    loop {
        let byte = b[*at];
        *at += 1;
        v |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return v;
        }
        shift += 7;
    }
}

fn write_leb(mut v: u32, out: &mut Vec<u8>) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// `core` with `remove` bytes at module offset `at` (inside the one
/// function body) replaced by `insert`; the body and code section sizes are
/// re-encoded.
fn splice_code(core: &[u8], at: usize, remove: usize, insert: &[u8]) -> Vec<u8> {
    let mut pos = 8;
    while pos < core.len() {
        let id = core[pos];
        let mut c = pos + 1;
        let size = read_leb(core, &mut c) as usize;
        let end = c + size;
        if id == 10 {
            assert_eq!(read_leb(core, &mut c), 1, "one function body");
            let body_size = read_leb(core, &mut c) as usize;
            let body = c..c + body_size;
            assert_eq!(body.end, end);
            assert!(body.contains(&at) && at + remove <= body.end);
            let mut new_body = core[body.start..at].to_vec();
            new_body.extend_from_slice(insert);
            new_body.extend_from_slice(&core[at + remove..body.end]);
            let mut contents = Vec::new();
            write_leb(1, &mut contents);
            write_leb(new_body.len() as u32, &mut contents);
            contents.extend(new_body);
            let mut out = core[..pos].to_vec();
            out.push(10);
            write_leb(contents.len() as u32, &mut out);
            out.extend(contents);
            out.extend_from_slice(&core[end..]);
            return out;
        }
        pos = end;
    }
    panic!("no code section")
}

/// A core module wrapped into a component as `compile` does it, without
/// the validator.
fn wrap_core(core: &[u8]) -> Vec<u8> {
    let mut module = core.to_vec();
    let mut resolve = wit_parser::Resolve::new();
    let pkg = resolve
        .push_str("kapsel-shell.wit", kapsel_compile::SHELL_WIT)
        .unwrap();
    let world = resolve.select_world(&[pkg], Some("plan")).unwrap();
    wit_component::embed_component_metadata(
        &mut module,
        &resolve,
        world,
        wit_component::StringEncoding::UTF8,
        false,
    )
    .unwrap();
    wit_component::ComponentEncoder::default()
        .validate(true)
        .module(&module)
        .unwrap()
        .encode()
        .unwrap()
}

/// Scope exits (KC-R20 path) inside `$(...)`: a `${a:?m}` or `$(( ))` error
/// path that leaves status 1 instead of 2, or that stores 1 into the status
/// local and then 2 into another local right before the branch, no longer
/// matches its plan (#166). The branch's status is what the status local
/// holds, not what the last `local.set` of any local stored.
#[test]
fn kc900_validator_rejects_wrong_scope_exit_status() {
    use kapsel_plan::ParamOp;
    let p = plan(seq(vec![set(
        "X",
        cap(seq(vec![PStage::Call(callw(vec![
            lit("echo"),
            param("a", ParamOp::Error, lit("m")),
            ar(bin(AO::Div, num(1), av("b"))),
        ]))])),
    )]));
    let good = compile(&p).unwrap();
    kapsel_compile::validate(&p, &good).unwrap();
    let core = kapsel_compile::compile_core(&p).unwrap();
    // Control: the unchanged core module, wrapped here, validates.
    kapsel_compile::validate(&p, &wrap_core(&core)).unwrap();
    for import in ["param", "arith-fail"] {
        // i32.const 2 -> i32.const 1
        let at = const_two_after(&good, import);
        assert!(!at.is_empty(), "no i32.const 2 after {import}");
        for at in at {
            let mut bad = good.clone();
            bad[at + 1] = 0x01;
            let e = kapsel_compile::validate(&p, &bad).unwrap_err();
            assert_eq!(e.code, code::VALIDATOR, "{import} at {at}: {e}");
            assert!(
                e.to_string().contains("Store(\"s\", \"1\")"),
                "{import} at {at}: {e}"
            );
        }
    }
    // On the arith-fail path: [i32.const 2, local.set 0, br d] ->
    // [i32.const 1, local.set 0, i32.const 2, local.set h, br d], h being
    // the param handle's local, which nothing reads after this point.
    let h = param_handle_local(&core);
    // The zero-divisor check's path, the first of `/`'s two.
    let at = const_two_after(&core, "arith-fail")[0];
    assert_eq!(core[at..at + 5], [0x41, 0x02, 0x21, 0x00, 0x0c]);
    let decoy = splice_code(&core, at, 4, &[0x41, 0x01, 0x21, 0x00, 0x41, 0x02, 0x21, h]);
    let e = kapsel_compile::validate(&p, &wrap_core(&decoy)).unwrap_err();
    assert_eq!(e.code, code::VALIDATOR, "{e}");
    assert!(e.to_string().contains("Store(\"s\", \"1\")"), "{e}");
}

/// The local the first `param` call's handle is stored into.
fn param_handle_local(core: &[u8]) -> u8 {
    use wasmparser::{Operator, Parser, Payload, TypeRef};
    let mut names = Vec::new();
    for p in Parser::new(0).parse_all(core) {
        match p.unwrap() {
            Payload::ImportSection(r) => {
                for i in r.into_imports() {
                    let i = i.unwrap();
                    if let TypeRef::Func(_) = i.ty {
                        names.push(i.name.to_string());
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                let mut ops = body.get_operators_reader().unwrap();
                let mut after = false;
                while !ops.eof() {
                    match ops.read().unwrap() {
                        Operator::Call { function_index } => {
                            after = names[function_index as usize] == "param";
                        }
                        Operator::LocalSet { local_index } if after => {
                            assert!(local_index < 0x80 && local_index != 0);
                            return local_index as u8;
                        }
                        _ => after = false,
                    }
                }
            }
            _ => {}
        }
    }
    panic!("no param call")
}

// ---- the validator compares conditions, branches and statuses -----------------

/// Pairs of plans with the same commands that differ in one condition, status
/// or word kind. Neither plan's component passes for the other plan.
#[test]
fn kc900_validator_rejects_swapped_conditions() {
    let looped = |until| {
        plan(vec![one(PStage::While {
            until,
            condition: seq(vec![c("test a")]),
            body: seq(vec![c("echo b")]),
        })])
    };
    let word = |w: PWord| plan(seq(vec![PStage::Call(callw(vec![lit("echo"), w]))]));
    let quoted = PWord {
        parts: vec![PPart::Var {
            name: "X".into(),
            quoted: true,
        }],
    };
    let two_parts = PWord {
        parts: ["a", "b"]
            .map(|t| PPart::Lit {
                text: t.into(),
                quoted: false,
            })
            .to_vec(),
    };
    let pairs = [
        ("&& / ||", p_and(), p_or()),
        ("while / until", looped(false), looped(true)),
        ("a / ! a", plan(seq(vec![c("test a")])), p_not()),
        ("literal / variable", word(lit("${X}")), word(var("X"))),
        ("literal / quoted", word(lit("\"${X}\"")), word(quoted)),
        ("one part / two", word(lit("ab")), word(two_parts)),
    ];
    let mut accepted = Vec::new();
    for (name, p, q) in &pairs {
        for (plan, other) in [(p, q), (q, p)] {
            let (own, foreign) = (compile(plan).unwrap(), compile(other).unwrap());
            kapsel_compile::validate(plan, &own).unwrap();
            assert_ne!(own, foreign, "{name}: the two compile alike");
            match kapsel_compile::validate(plan, &foreign) {
                Err(e) => assert_eq!(e.code, code::VALIDATOR, "{name}: {e}"),
                Ok(()) => accepted.push(*name),
            }
        }
    }
    assert!(accepted.is_empty(), "accepted: {accepted:?}");
}

/// A fixed list of single-operator changes in `run`, for every named plan:
/// `eqz` dropped, `ge_u` to `lt_u`, an `if` or `br_if` inverted, a branch
/// depth 0 to 2, a constant from 0 to 62 plus one, a store dropped, a read
/// of local 0 as 0. Each that still makes a valid module is refused. It says
/// nothing about other operators, inserted code or several changes at once.
/// Reports how many were tried, so an empty sweep is not a pass.
#[test]
fn kc900_validator_rejects_every_changed_control_operator() {
    use wasmparser::{Operator, Parser, Payload};
    let (mut tried, mut accepted) = (BTreeMap::<&str, u32>::new(), Vec::new());
    for (name, p) in all_plans() {
        let core = kapsel_compile::compile_core(&p).unwrap();
        kapsel_compile::validate(&p, &wrap_core(&core))
            .unwrap_or_else(|e| panic!("{name}: control: {e}"));
        let mut ops = Vec::new();
        for pl in Parser::new(0).parse_all(&core) {
            if let Payload::CodeSectionEntry(body) = pl.unwrap() {
                let mut r = body.get_operators_reader().unwrap();
                while !r.eof() {
                    let at = r.original_position() as usize;
                    let op = r.read().unwrap();
                    ops.push((at, r.original_position() as usize - at, op));
                }
            }
        }
        for (at, len, op) in ops {
            let mut edits: Vec<(&'static str, Vec<u8>)> = Vec::new();
            match op {
                // Dropping `i32.eqz` keeps the types and inverts the test.
                Operator::I32Eqz => edits.push(("eqz dropped", vec![])),
                Operator::I32GeU => edits.push(("ge_u to lt_u", vec![0x49])),
                Operator::If { .. } => {
                    let mut b = vec![0x45];
                    b.extend_from_slice(&core[at..at + len]);
                    edits.push(("if inverted", b));
                }
                Operator::BrIf { relative_depth } => {
                    edits.push(("br_if inverted", vec![0x45, 0x0d, relative_depth as u8]));
                    for d in [0, 1, 2] {
                        if d != relative_depth {
                            edits.push(("br_if depth", vec![0x0d, d as u8]));
                        }
                    }
                }
                Operator::Br { relative_depth } => {
                    for d in [0, 1, 2] {
                        if d != relative_depth {
                            edits.push(("br depth", vec![0x0c, d as u8]));
                        }
                    }
                }
                Operator::I32Const { value } if (0..63).contains(&value) => {
                    edits.push(("const + 1", vec![0x41, value as u8 + 1]));
                }
                // `drop`: the value is not stored.
                Operator::LocalSet { .. } => edits.push(("store dropped", vec![0x1a])),
                // A status read replaced by 0.
                Operator::LocalGet { local_index: 0 } => {
                    edits.push(("status read as 0", vec![0x41, 0x00]))
                }
                _ => {}
            }
            for (kind, bytes) in edits {
                let bad = splice_code(&core, at, len, &bytes);
                if wasmparser::Validator::new().validate_all(&bad).is_err() {
                    continue;
                }
                *tried.entry(kind).or_default() += 1;
                if kapsel_compile::validate(&p, &wrap_core(&bad)).is_ok() {
                    accepted.push(format!("{name}: {kind} at {at}"));
                }
            }
        }
    }
    println!("changed operators tried: {tried:?}");
    assert!(tried.len() >= 9, "sweep too small: {tried:?}");
    assert!(
        accepted.is_empty(),
        "{} of {} accepted: {accepted:#?}",
        accepted.len(),
        tried.values().sum::<u32>()
    );
}

// ---- modules that stop early, or whose arguments change ----------------------

/// `run`'s body start and operators: (offset, length, operator).
fn ops_of(core: &[u8]) -> (usize, Vec<(usize, usize, wasmparser::Operator<'_>)>) {
    for payload in wasmparser::Parser::new(0).parse_all(core) {
        if let wasmparser::Payload::CodeSectionEntry(body) = payload.unwrap() {
            let mut r = body.get_operators_reader().unwrap();
            let mut out = Vec::new();
            while !r.eof() {
                let at = r.original_position() as usize;
                let op = r.read().unwrap();
                out.push((at, r.original_position() as usize - at, op));
            }
            return (body.range().start as usize, out);
        }
    }
    panic!("no code")
}

/// The core with its data section replaced; and the data of its first segment.
fn with_data(core: &[u8], segments: &[(i32, Vec<u8>)]) -> Vec<u8> {
    use wasm_encoder::Encode;
    let (mut pos, mut out) = (8, core[..8].to_vec());
    while pos < core.len() {
        let mut c = pos + 1;
        let end = read_leb(core, &mut c) as usize + c;
        if core[pos] != 11 {
            out.extend_from_slice(&core[pos..end]);
        }
        pos = end;
    }
    let mut d = wasm_encoder::DataSection::new();
    for (at, bytes) in segments {
        d.active(
            0,
            &wasm_encoder::ConstExpr::i32_const(*at),
            bytes.iter().copied(),
        );
    }
    out.push(11);
    d.encode(&mut out);
    out
}
fn data_of(core: &[u8]) -> Vec<u8> {
    for payload in wasmparser::Parser::new(0).parse_all(core) {
        if let wasmparser::Payload::DataSection(r) = payload.unwrap() {
            return r.into_iter().next().unwrap().unwrap().data.to_vec();
        }
    }
    panic!("no data")
}
fn i32_const(v: i32) -> Vec<u8> {
    use wasm_encoder::Encode;
    let mut b = Vec::new();
    wasm_encoder::Instruction::I32Const(v).encode(&mut b);
    b
}
/// The core with `n` i64 locals more; the index of the first.
fn with_i64_locals(core: &[u8], n: u32) -> (Vec<u8>, u32) {
    let (start, ops) = ops_of(core);
    let mut at = start;
    assert_eq!(read_leb(core, &mut at), 1, "one group of locals");
    let i32s = read_leb(core, &mut at);
    let mut b = vec![2];
    write_leb(i32s, &mut b);
    b.push(0x7f);
    write_leb(n, &mut b);
    b.push(0x7e);
    (splice_code(core, start, ops[0].0 - start, &b), i32s)
}

fn refused(what: &str, p: &Plan, component: &[u8]) -> String {
    wasmparser::Validator::new()
        .validate_all(component)
        .unwrap_or_else(|e| panic!("{what}: not a valid component: {e}"));
    let e = kapsel_compile::validate(p, component).expect_err(what);
    assert_eq!(e.code, code::VALIDATOR, "{what}: {e}");
    let e = e.to_string();
    assert!(e.len() < 2_000, "{what}: a message of {} bytes", e.len());
    e
}

/// A division belongs after its checks, and only where the plan has one.
#[test]
fn kc900_validator_rejects_a_division_that_can_trap() {
    let p = p_seq();
    let (core, l) = with_i64_locals(&kapsel_compile::compile_core(&p).unwrap(), 1);
    kapsel_compile::validate(&p, &wrap_core(&core)).unwrap();
    let ops = ops_of(&core).1;
    let second = ops
        .iter()
        .rposition(|o| matches!(o.2, wasmparser::Operator::Call { function_index: 8 }))
        .unwrap();
    for at in [ops[0].0, ops[second - 1].0] {
        // i64.const 1; i64.const 0; i64.div_s (or rem_s); local.set l
        for f in [0x7f, 0x81] {
            let bad = splice_code(&core, at, 0, &[0x42, 1, 0x42, 0, f, 0x21, l as u8]);
            refused("an unused division", &p, &wrap_core(&bad));
        }
    }

    let p = plan(seq(vec![PStage::Call(callw(vec![
        lit("echo"),
        ar(bin(AO::Div, num(1), num(0))),
    ]))]));
    let core = kapsel_compile::compile_core(&p).unwrap();
    let (start, ops) = ops_of(&core);
    let div = ops
        .iter()
        .position(|o| matches!(o.2, wasmparser::Operator::I64DivS))
        .unwrap();
    let get = |i: usize| match ops[i].2 {
        wasmparser::Operator::LocalGet { local_index } => local_index as u8,
        _ => panic!("operand {i}"),
    };
    let (l, r) = (get(div - 2), get(div - 1));
    let mut at = start;
    read_leb(&core, &mut at);
    let i32s = read_leb(&core, &mut at) as u8;
    at += 1;
    let i64s = core[at];
    let new = i32s + i64s;
    let set = ops
        .iter()
        .find(|o| matches!(o.2, wasmparser::Operator::LocalSet { local_index } if local_index == u32::from(l)))
        .unwrap();
    // The division right after its operands are stored, its result used later.
    let c = splice_code(&core, ops[div - 2].0, 5, &[0x20, new]);
    let c = splice_code(&c, set.0 + set.1, 0, &[0x20, l, 0x20, r, 0x7f, 0x21, new]);
    let c = splice_code(&c, at, 1, &[i64s + 1]);
    refused("a division before its check", &p, &wrap_core(&c));
}

/// Lists and return areas the host would refuse: misaligned or outside the
/// memory, also when the list is empty.
#[test]
fn kc900_validator_rejects_pointers_the_host_refuses() {
    let p = plan(seq(vec![PStage::Call(callw(vec![
        lit("echo"),
        ar(av("x")),
    ]))]));
    let core = kapsel_compile::compile_core(&p).unwrap();
    let ops = ops_of(&core).1;
    let load = ops
        .iter()
        .position(|o| matches!(o.2, wasmparser::Operator::I32Load8U { .. }))
        .unwrap();
    let wasmparser::Operator::I32Const { value: ret } = ops[load - 1].2 else {
        panic!("return area")
    };
    for to in [ret + 1, ret + 4, 40_001, 0x7fff_fff0] {
        let mut c = core.clone();
        while let Some((at, n)) = ops_of(&c).1.iter().find_map(|o| {
            matches!(o.2, wasmparser::Operator::I32Const { value } if value == ret)
                .then_some((o.0, o.1))
        }) {
            c = splice_code(&c, at, n, &i32_const(to));
        }
        refused(&format!("a return area at {to}"), &p, &wrap_core(&c));
    }

    let p = p_single();
    let core = kapsel_compile::compile_core(&p).unwrap();
    let ops = ops_of(&core).1;
    let call = ops
        .iter()
        .position(|o| matches!(o.2, wasmparser::Operator::Call { function_index: 1 }))
        .unwrap();
    // argv, assignments, redirects: each list's pointer.
    for i in [call - 8, call - 6, call - 4] {
        for to in [17, 0x7fff_fff0, -4] {
            let bad = splice_code(&core, ops[i].0, ops[i].1, &i32_const(to));
            refused(&format!("list {i} at {to}"), &p, &wrap_core(&bad));
        }
    }
    // argv read correctly from an odd address.
    let wasmparser::Operator::I32Const { value: argv } = ops[call - 8].2 else {
        panic!("argv")
    };
    let mut d = data_of(&core);
    let list = d[argv as usize - 16..argv as usize].to_vec();
    if d.len().is_multiple_of(2) {
        d.push(0);
    }
    let odd = 16 + d.len() as i32;
    d.extend(list);
    let bad = splice_code(&core, ops[call - 8].0, ops[call - 8].1, &i32_const(odd));
    refused(
        "argv at an odd address",
        &p,
        &wrap_core(&with_data(&bad, &[(16, d)])),
    );
}

/// The arguments are read from the main module's one data segment, so
/// nothing else may write that memory before `run`.
#[test]
fn kc900_validator_rejects_a_second_source_of_argument_data() {
    use wasm_encoder::*;
    let p = p_single();
    let core = kapsel_compile::compile_core(&p).unwrap();
    let data = data_of(&core);
    // Control: the same data, encoded here.
    kapsel_compile::validate(&p, &wrap_core(&with_data(&core, &[(16, data.clone())]))).unwrap();
    let word = 16 + data.windows(5).position(|w| w == b"hello").unwrap() as i32;
    let two = with_data(&core, &[(16, data.clone()), (word, b"other".to_vec())]);
    refused("a second data segment", &p, &wrap_core(&two));
    let far = with_data(&core, &[(16, data.clone()), (1 << 30, vec![1])]);
    refused("a data segment far away", &p, &wrap_core(&far));

    // Another core module with the main module's memory and a data segment.
    let mut m = Module::new();
    let mut imports = ImportSection::new();
    imports.import(
        "m",
        "memory",
        MemoryType {
            minimum: 1,
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        },
    );
    m.section(&imports);
    let mut d = DataSection::new();
    d.active(0, &ConstExpr::i32_const(word), b"other".iter().copied());
    m.section(&d);
    let bytes = m.finish();
    let good = compile(&p).unwrap();
    let mut tried = 0;
    for instance in 0u32..8 {
        for module in 0u32..8 {
            let mut c = good.clone();
            c.push(1);
            bytes.len().encode(&mut c);
            c.extend(&bytes);
            // (core instance (instantiate module (with "m" (instance instance))))
            let mut b = Vec::new();
            1u32.encode(&mut b);
            b.push(0);
            module.encode(&mut b);
            1u32.encode(&mut b);
            "m".encode(&mut b);
            b.push(0x12);
            instance.encode(&mut b);
            c.push(2);
            b.len().encode(&mut c);
            c.extend(b);
            if wasmparser::Validator::new().validate_all(&c).is_ok() {
                tried += 1;
                refused("a module that fills the memory", &p, &c);
            }
        }
    }
    assert!(tried > 0, "no valid component tried");
}

/// The walk's work is bounded by the plan, not by how often a small module
/// repeats a value or a text.
#[test]
fn kc900_validator_bounds_its_work() {
    let p = p_single();
    let core = kapsel_compile::compile_core(&p).unwrap();
    // x1 = x0 + x0, x2 = x1 + x1, ...: over 2^20 characters written out.
    let n = 20;
    let (long, first) = with_i64_locals(&core, n + 1);
    let mut b = vec![0x42, 1, 0x21];
    write_leb(first, &mut b);
    for i in 0..n {
        for _ in 0..2 {
            b.push(0x20);
            write_leb(first + i, &mut b);
        }
        b.extend([0x7c, 0x21]);
        write_leb(first + i + 1, &mut b);
    }
    let at = ops_of(&long).1[0].0;
    let e = refused(
        "a doubling value",
        &p,
        &wrap_core(&splice_code(&long, at, 0, &b)),
    );
    assert!(e.contains("computed value"), "{e}");

    // eqz(eqz(...1)): an i32 value.
    let at = ops_of(&core).1[0].0;
    let mut b = vec![0x41, 1];
    b.extend([0x45; 500]);
    b.push(0x1a);
    let e = refused(
        "a long i32 value",
        &p,
        &wrap_core(&splice_code(&core, at, 0, &b)),
    );
    assert!(e.contains("computed value"), "{e}");

    // `k` words that are all the same list of `k` parts: one text, an empty
    // text, a capture.
    let ops = ops_of(&core).1;
    let call = ops
        .iter()
        .position(|o| matches!(o.2, wasmparser::Operator::Call { function_index: 1 }))
        .unwrap();
    let (at, n) = (ops[call - 8].0, ops[call - 8].1 + ops[call - 7].1);
    let k = 100u32;
    let (parts, text) = (16 + 8 * k, 16 + 24 * k);
    for part in [[0, text, k, 0], [0, text, 0, 0], [3, 0, 0, 0]] {
        let mut d = Vec::new();
        for _ in 0..k {
            d.extend([parts, k].map(u32::to_le_bytes).concat());
        }
        for _ in 0..k {
            d.extend(part.map(u32::to_le_bytes).concat());
        }
        d.extend(vec![b'a'; k as usize]);
        let list = [i32_const(16), i32_const(k as i32)].concat();
        let bad = with_data(&splice_code(&core, at, n, &list), &[(16, d)]);
        let e = refused("a shared list", &p, &wrap_core(&bad));
        assert!(e.contains("argument text"), "{part:?}: {e}");
    }
}

/// The events are read from one core module; the component must run that one.
/// Here it runs another plan's module, whose exports are renamed where the
/// parts are connected, and holds the plan's own module connected to nothing.
#[test]
fn kc900_validator_rejects_a_component_that_runs_another_module() {
    let own = compile(&p_single()).unwrap();
    let other = compile(&p_seq()).unwrap();
    // The first core module section of a component, header included.
    let mut at = 8;
    let module = loop {
        let start = at;
        let id = own[at];
        at += 1;
        at += read_leb(&own, &mut at) as usize;
        if id == 1 {
            break own[start..at].to_vec();
        }
    };
    let names: Vec<usize> = (0..other.len() - 4)
        .filter(|i| &other[*i..*i + 4] == b"\x03run")
        .collect();
    let (mut tried, mut accepted) = (0, Vec::new());
    for pick in 1u32..1 << names.len() {
        let mut c = other.clone();
        for (k, i) in names.iter().enumerate() {
            if pick >> k & 1 == 1 {
                c[i + 3] = b'x';
            }
        }
        c.extend(&module);
        if wasmparser::Validator::new().validate_all(&c).is_ok() {
            tried += 1;
            if kapsel_compile::validate(&p_single(), &c).is_ok() {
                accepted.push(pick);
            }
        }
    }
    assert!(tried > 0, "no valid component tried");
    assert!(accepted.is_empty(), "accepted: {accepted:?} of {tried}");
}

/// The sections of a core module: id and body.
fn sections(core: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let (mut at, mut out) = (8, Vec::new());
    while at < core.len() {
        let id = core[at];
        at += 1;
        let n = read_leb(core, &mut at) as usize;
        out.push((id, core[at..at + n].to_vec()));
        at += n;
    }
    out
}

fn from_sections(sections: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    for (id, body) in sections {
        out.push(*id);
        write_leb(body.len() as u32, &mut out);
        out.extend(body);
    }
    out
}

/// The module holds the compiler's sections and exports and no others: a
/// table can stop it before `run`, and `cabi_post_run` runs after it.
#[test]
fn kc900_validator_rejects_other_sections_and_exports() {
    let p = p_single();
    let core = kapsel_compile::compile_core(&p).unwrap();
    let own = sections(&core);
    assert_eq!(from_sections(&own), core);
    let after = |id: u8, new: (u8, Vec<u8>), s: &[(u8, Vec<u8>)]| {
        let mut s = s.to_vec();
        let at = s.iter().rposition(|x| x.0 == id).unwrap() + 1;
        s.insert(at, new);
        s
    };
    let changed = |id: u8, f: &dyn Fn(&mut Vec<u8>)| {
        let mut s = own.clone();
        f(&mut s.iter_mut().find(|x| x.0 == id).unwrap().1);
        s
    };
    let export = |name: &'static str, index: u8| {
        changed(7, &move |b| {
            b[0] += 1;
            b.push(name.len() as u8);
            b.extend(name.bytes());
            b.extend([0, index]);
        })
    };
    let table = after(3, (4, vec![1, 0x70, 0, 0]), &own);
    let cases = [
        ("a table", table.clone()),
        (
            "an element segment outside its table",
            after(7, (9, vec![1, 0, 0x41, 5, 0x0b, 1, 0]), &table),
        ),
        (
            "a global",
            after(5, (6, vec![1, 0x7f, 0, 0x41, 7, 0x0b]), &own),
        ),
        (
            "a passive data segment",
            changed(11, &|b| {
                b[0] = 2;
                b.extend([1, 1, 0]);
            }),
        ),
        (
            "more memory than the data needs",
            changed(5, &|b| *b = vec![1, 0, 2]),
        ),
        (
            "a limit on the memory",
            changed(5, &|b| *b = vec![1, 1, 1, 1]),
        ),
        ("post-return set-status", export("cabi_post_run", 3)),
        ("post-return site", export("cabi_post_run", 8)),
    ];
    let mut accepted = Vec::new();
    for (what, s) in cases {
        let c = wrap_core(&from_sections(&s));
        wasmparser::Validator::new().validate_all(&c).unwrap();
        if kapsel_compile::validate(&p, &c).is_ok() {
            accepted.push(what);
        }
    }
    assert!(accepted.is_empty(), "accepted: {accepted:?}");
}

/// KD-13: the parser allows only text and `$name` in an operator's word. The
/// host would get a capture part whose pipe nothing filled.
#[test]
fn kd13_expansion_in_an_operator_word() {
    use kapsel_plan::ParamOp;
    for inner in [
        cap(seq(vec![c("echo a")])),
        param("y", ParamOp::Default, lit("z")),
        ar(num(1)),
    ] {
        let p = plan(seq(vec![PStage::Call(callw(vec![
            lit("echo"),
            param("x", ParamOp::Default, inner),
        ]))]));
        assert_kc001(&p, "param-op", None);
    }
}

/// KD-14: sh has no empty body, so a plan with one has no defined status.
#[test]
fn kd14_empty_body() {
    let some = || seq(vec![c("echo a")]);
    let branch = |body| PIfBranch {
        condition: some(),
        body,
    };
    let cases = [
        PStage::For {
            var: "i".into(),
            items: vec![lit("a")],
            body: vec![],
        },
        PStage::While {
            until: false,
            condition: some(),
            body: vec![],
        },
        PStage::While {
            until: true,
            condition: some(),
            body: vec![],
        },
        PStage::If {
            branches: vec![branch(some()), branch(vec![])],
            else_body: None,
        },
        PStage::If {
            branches: vec![branch(some())],
            else_body: Some(vec![]),
        },
    ];
    for (i, s) in cases.into_iter().enumerate() {
        let r = compile(&plan(seq(vec![s]))).map(|_| ()).map_err(|e| e.code);
        assert_eq!(r, Err(code::UNSUPPORTED), "case {i}");
    }
}

/// No module is right for a plan the compiler declines.
#[test]
fn validate_refuses_plans_the_compiler_declines() {
    let set_x = |argv: Vec<PWord>| {
        plan(seq(vec![PStage::Call(Call {
            tool: None,
            argv,
            assignments: vec![("X".into(), lit("1"))],
            redirects: vec![],
            span: Span::new(0, 1),
        })]))
    };
    let good = set_x(vec![]);
    let module = compile(&good).unwrap();
    kapsel_compile::validate(&good, &module).unwrap();
    let e = kapsel_compile::validate(&set_x(vec![lit("rm"), lit("f")]), &module).unwrap_err();
    assert_eq!(e.code, code::UNSUPPORTED);
    let mut other = good;
    other.schema = "kapsel.plan.v9".into();
    let e = kapsel_compile::validate(&other, &module).unwrap_err();
    assert_eq!(e.code, code::SCHEMA);
}

/// `elif` and `case` clauses are a list, not nesting: their number is not
/// bounded by the parser's depth limit, and must not use up the stack.
#[test]
fn long_elif_and_case_chains_compile() {
    let n = 10_000;
    let elif = PStage::If {
        branches: (0..n)
            .map(|_| PIfBranch {
                condition: seq(vec![c("test a")]),
                body: seq(vec![c(":")]),
            })
            .collect(),
        else_body: None,
    };
    let case = PStage::Case {
        word: lit("a"),
        clauses: (0..n)
            .map(|_| PCaseClause {
                patterns: vec![lit("b")],
                body: vec![],
            })
            .collect(),
    };
    for s in [elif, case] {
        compile(&plan(seq(vec![s]))).unwrap();
    }
}

/// Values the module leaves on the operand stack are looked through at every
/// store, so their number is bounded.
#[test]
fn kc900_validator_bounds_the_operand_stack() {
    let p = p_single();
    let core = kapsel_compile::compile_core(&p).unwrap();
    let at = ops_of(&core).1[0].0;
    let bad = splice_code(
        &core,
        at,
        0,
        &[[0x41u8, 0].repeat(1000), vec![0x1a; 1000]].concat(),
    );
    let e = refused("1000 values", &p, &wrap_core(&bad));
    assert!(e.contains("operand stack"), "{e}");
}

/// The host's engine loads neither references nor garbage-collected types,
/// so a module that names one never starts.
#[test]
fn kc900_validator_rejects_types_the_host_cannot_load() {
    let p = p_single();
    let core = kapsel_compile::compile_core(&p).unwrap();
    let mut cases = Vec::new();
    // anyref, exnref, externref: as the type of an unused local ...
    for t in [0x6e, 0x69, 0x6f] {
        let (with, i32s) = with_i64_locals(&core, 1);
        let at = ops_of(&with).1[0].0 - 1;
        assert_eq!(with[at], 0x7e, "{i32s} i32 locals, then the i64 one");
        cases.push((t, "local", splice_code(&with, at, 1, &[t])));
    }
    // ... in an unused function type, and an unused struct type.
    for new in [vec![0x60, 1, 0x6f, 0], vec![0x5f, 0]] {
        let mut s = sections(&core);
        assert_eq!(s[0].0, 1);
        s[0].1[0] += 1;
        s[0].1.extend(&new);
        cases.push((new[0], "type", from_sections(&s)));
    }
    let mut accepted = Vec::new();
    for (t, what, module) in cases {
        let c = wrap_core(&module);
        assert!(wasmtime::component::Component::new(engine(), &c).is_err());
        if kapsel_compile::validate(&p, &c).is_ok() {
            accepted.push(format!("{what} {t:#x}"));
        }
    }
    assert!(accepted.is_empty(), "accepted: {accepted:?}");
}

/// Values that end in no event cost memory too: their total length is
/// bounded by the plan's. The deepest expressions stay below the bound.
#[test]
fn kc900_validator_bounds_computed_values() {
    let echo = |e: Arith| plan(seq(vec![PStage::Call(callw(vec![lit("echo"), ar(e)]))]));
    let shapes: [&dyn Fn(Arith) -> Arith; 15] = [
        &|e| un(AO::Neg, e),
        &|e| bin(AO::Div, e, num(3)),
        &|e| bin(AO::Rem, num(7), e),
        &|e| bin(AO::Shl, e, num(1)),
        &|e| bin(AO::Eq, e, num(1)),
        &|e| asg("x", Some(AO::Sub), e),
        &|e| un(AO::Not, e),
        &|e| un(AO::BitNot, e),
        &|e| bin(AO::Add, e, num(1)),
        &|e| bin(AO::Lt, num(1), e),
        &|e| bin(AO::And, e, num(1)),
        &|e| bin(AO::Or, num(1), e),
        &|e| Arith::Cond {
            cond: Box::new(num(1)),
            then: Box::new(num(2)),
            other: Box::new(e),
        },
        &|e| Arith::Cond {
            cond: Box::new(e),
            then: Box::new(num(2)),
            other: Box::new(num(3)),
        },
        &|e| asg("x", None, e),
    ];
    // Every shape inside every other, in turn.
    for (i, f) in shapes.iter().enumerate() {
        for (j, g) in shapes.iter().enumerate() {
            let e = (1..64).fold(num(1), |e, n| if n % 2 == 0 { f(e) } else { g(e) });
            compile(&echo(e)).unwrap_or_else(|e| panic!("shapes {i} and {j}: {e}"));
        }
    }

    let p = plan(seq(vec![c(&format!("echo {}", "a".repeat(10_000)))]));
    let (core, first) = with_i64_locals(&kapsel_compile::compile_core(&p).unwrap(), 2_012);
    // Doubles to 2^11 terms, then computes from that value again and again.
    let mut b = vec![0x42, 1, 0x21];
    write_leb(first, &mut b);
    for i in 0..2_011 {
        let from = first + i.min(10);
        b.push(0x20);
        write_leb(from, &mut b);
        if i < 10 {
            b.push(0x20);
            write_leb(from, &mut b);
            b.push(0x7c);
        } else {
            b.extend([0x50, 0xad]);
        }
        b.push(0x21);
        write_leb(first + i + 1, &mut b);
    }
    let at = ops_of(&core).1[0].0;
    let e = refused(
        "many values",
        &p,
        &wrap_core(&splice_code(&core, at, 0, &b)),
    );
    assert!(e.contains("more work than the plan needs"), "{e}");
}

/// `i32.const -1; i32.const 1; i32.add` is 0, the plan's i64 value
/// 4294967295 + 1 is not. A check on the first is not a check on the second.
#[test]
fn kc900_validator_tells_i32_from_i64_calculations() {
    use wasmparser::Operator;
    let wraps = [0x41, 0x7f, 0x41, 0x01, 0x6a];
    let ge_u_64 = [i32_const(64), vec![0x4f]].concat();
    type Is = fn(&Operator<'_>) -> bool;
    // Operator, check, operators before the check that it replaces, the new
    // check: i32.eqz, or i32.const 64; i32.ge_u.
    let cases: [(AO, Is, usize, Vec<u8>); 2] = [
        (AO::Div, |o| matches!(o, Operator::I64Eqz), 1, vec![0x45]),
        (AO::Shl, |o| matches!(o, Operator::I64GeU), 2, ge_u_64),
    ];
    for (op, is_check, before, check) in cases {
        let what = format!("{op:?}");
        let e = bin(op, num(1), bin(AO::Add, num(4_294_967_295), num(1)));
        let p = plan(seq(vec![PStage::Call(callw(vec![lit("echo"), ar(e)]))]));
        let core = kapsel_compile::compile_core(&p).unwrap();
        let ops = ops_of(&core).1;
        let i = ops.iter().position(|(_, _, o)| is_check(o)).unwrap();
        let from = ops[i - before].0;
        let to = ops[i].0 + ops[i].1;
        let new = [&wraps[..], &check].concat();
        refused(
            &what,
            &p,
            &wrap_core(&splice_code(&core, from, to - from, &new)),
        );
    }
}

/// The host's engine does not load a module with one of these custom
/// sections, or with imports written as a group.
#[test]
fn kc900_validator_rejects_other_custom_sections_and_import_groups() {
    let p = p_single();
    let core = kapsel_compile::compile_core(&p).unwrap();
    let mut cases = Vec::new();
    for name in ["webidl-bindings", "wasm-interface-types", "anything"] {
        let mut s = sections(&core);
        s.push((0, [&[name.len() as u8], name.as_bytes()].concat()));
        cases.push((name, from_sections(&s)));
    }
    let mut imports = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&core) {
        if let wasmparser::Payload::ImportSection(r) = payload.unwrap() {
            imports.extend(r.into_imports().map(Result::unwrap));
        }
    }
    let host = kapsel_compile::HOST_INTERFACE;
    let mut group = vec![1, host.len() as u8];
    group.extend(host.as_bytes());
    group.extend([0, 0x7f, imports.len() as u8]);
    for i in &imports {
        let wasmparser::TypeRef::Func(t) = i.ty else {
            unreachable!("only functions are imported")
        };
        group.push(i.name.len() as u8);
        group.extend(i.name.as_bytes());
        group.extend([0, t as u8]);
    }
    let mut s = sections(&core);
    assert_eq!(s[1].0, 2);
    s[1].1 = group;
    cases.push(("import group", from_sections(&s)));
    for (what, module) in cases {
        let c = wrap_core(&module);
        if what != "anything" {
            assert!(wasmtime::component::Component::new(engine(), &c).is_err());
        }
        refused(what, &p, &c);
    }
}

/// Values left on the operand stack are searched at every store: that work
/// counts too.
#[test]
fn kc900_validator_bounds_the_search_of_the_operand_stack() {
    let long = PStage::Call(callw(vec![lit("echo"), lit(&"a".repeat(2_000))]));
    let mut stages = vec![long];
    stages.extend((0..50).map(|_| set("x", lit("1"))));
    let p = plan(seq(stages));
    let core = kapsel_compile::compile_core(&p).unwrap();
    // x1 = x0 + x0, x2 = x1 + x1, ...: a value 1,000 to 2,000 long.
    let n = 7;
    let (core, first) = with_i64_locals(&core, n + 1);
    let mut b = vec![0x42, 1, 0x21];
    write_leb(first, &mut b);
    for i in 0..n {
        for _ in 0..2 {
            b.push(0x20);
            write_leb(first + i, &mut b);
        }
        b.extend([0x7c, 0x21]);
        write_leb(first + i + 1, &mut b);
    }
    // 200 times (eqz of it) + 1, left on the stack for the whole of `run`.
    for _ in 0..200 {
        b.push(0x20);
        write_leb(first + n, &mut b);
        b.extend([0x50, 0x41, 1, 0x6a]);
    }
    let core = splice_code(&core, ops_of(&core).1[0].0, 0, &b);
    let ops = ops_of(&core).1;
    let at = ops[ops.len() - 2].0;
    let mut b = vec![0x6a; 199];
    b.extend([0x21, 0]);
    let e = refused(
        "a full stack",
        &p,
        &wrap_core(&splice_code(&core, at, 0, &b)),
    );
    assert!(e.contains("more work than the plan needs"), "{e}");
}

/// Operators that make no event cost the same after a long event as before
/// it: an event is compared once, not at every operator that follows.
#[test]
fn kc900_validator_compares_each_event_once() {
    let p = plan(seq(vec![PStage::Call(callw(vec![
        lit("echo"),
        lit(&"a".repeat(2_000_000)),
    ]))]));
    let core = kapsel_compile::compile_core(&p).unwrap();
    let ops = ops_of(&core).1;
    let call = ops
        .iter()
        .find(|o| matches!(o.2, wasmparser::Operator::Call { function_index: 1 }))
        .unwrap();
    // eqz(eqz(... 1)), stored: the store is where both modules are refused.
    let idle = [&[0x41, 1][..], &[0x45; 3_000], &[0x21, 0]].concat();
    let time = |at: usize| {
        let c = wrap_core(&splice_code(&core, at, 0, &idle));
        let t = std::time::Instant::now();
        kapsel_compile::validate(&p, &c).unwrap_err();
        t.elapsed()
    };
    // In turn, so that a busy machine slows down both.
    let (before, after): (Vec<_>, Vec<_>) = (0..10)
        .map(|_| (time(ops[0].0), time(call.0 + call.1)))
        .unzip();
    let (before, after) = (before.iter().min().unwrap(), after.iter().min().unwrap());
    assert!(*after < 3 * *before, "{after:?}, against {before:?}");
}

/// Long values that stay on the stack are not counted again: the compiler
/// accepts its own module for a long sum beside many conditions.
#[test]
fn a_long_sum_beside_many_conditions_compiles() {
    fn tree(k: u32, leaf: &dyn Fn(Arith, Arith) -> Arith) -> Arith {
        if k == 0 {
            return num(1);
        }
        leaf(tree(k - 1, leaf), tree(k - 1, leaf))
    }
    let sum = tree(12, &|a, b| bin(AO::Add, a, b));
    let conditions = tree(9, &|a, b| Arith::Cond {
        cond: Box::new(num(1)),
        then: Box::new(a),
        other: Box::new(b),
    });
    // Reading a variable adds branches of its own.
    fn reads(k: u32) -> Arith {
        if k == 0 {
            return av("x");
        }
        Arith::Cond {
            cond: Box::new(num(1)),
            then: Box::new(reads(k - 1)),
            other: Box::new(reads(k - 1)),
        }
    }
    for beside in [conditions, reads(9)] {
        let e = bin(AO::Add, sum.clone(), beside);
        let words = vec![lit("echo"), ar(e)];
        compile(&plan(seq(vec![PStage::Call(callw(words))]))).unwrap();
    }
}

/// 32-bit values are computed text too, and counted.
#[test]
fn kc900_validator_counts_i32_calculations() {
    let p = plan(seq(vec![c(&format!("echo {}", "a".repeat(10_000)))]));
    let core = kapsel_compile::compile_core(&p).unwrap();
    let at = ops_of(&core).1[0].0;
    for (what, op) in [("eqz", vec![0x45]), ("add", vec![0x41, 1, 0x6a])] {
        // Ten values, none as long as the plan's text, then their sum.
        let mut b = [&[0x41, 1][..], &op.repeat(500)].concat().repeat(10);
        b.extend([0x6a; 9]);
        b.extend([0x21, 0]);
        let e = refused(what, &p, &wrap_core(&splice_code(&core, at, 0, &b)));
        assert!(e.contains("more work than the plan needs"), "{what}: {e}");
    }
}
