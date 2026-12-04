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
    AndOrOp, Call, Grants, PAndOr, PLAN_SCHEMA, PPart, PPipeline, PRedirect, PRedirectTarget,
    PStage, PWord, Plan, RedirectOp, Span, Tool,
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
            kapsel_plan::PCaseClause {
                patterns: vec![lit("a"), lit("b")],
                body: seq(vec![c("echo ab")]),
            },
            kapsel_plan::PCaseClause {
                patterns: vec![lit("c")],
                body: vec![],
            },
            kapsel_plan::PCaseClause {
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
    assert_eq!(DECLINED.len(), 11);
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
        clauses: vec![kapsel_plan::PCaseClause {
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
            clauses: vec![kapsel_plan::PCaseClause {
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
            assert!(e.to_string().contains("Some(1)"), "{import} at {at}: {e}");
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
                e.to_string().contains("ExitScope(Some(1))"),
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
    assert!(e.to_string().contains("ExitScope(None)"), "{e}");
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
