//! KS-R001's decision (REQ-KS-029): can the right-hand side of `||` end
//! with a status other than 0?
//!
//! Every simple command is a leaf read through the status model
//! ([`crate::model`]): a fresh 8-bit status and a 1-bit "it exited" flag,
//! constrained to the outcomes its entry allows. The leaves are composed as
//! the compiled plan composes them (`kapsel-compile`'s KC-R rules) into one
//! QF_BV query: `!`, `&&`, `||`, lists, pipelines (the last stage's status,
//! no pipefail; every stage of two or more runs in a subshell, so an `exit`
//! there ends only the stage), `{ }`, `if` and `case` (the taken branch's
//! status, 0 when none is taken), loops (the last body run's status, 0 when
//! the body never runs), and `$(...)` in assignments (the last capture's
//! status, run in a subshell). ordeal is asked whether some choice of leaf
//! outcomes, after a left-hand side that failed (`$?` not 0), ends with a
//! status other than 0:
//!
//! - unsat: no choice does. If some outcome exists at all (a second query,
//!   sat), the right-hand side is refused, with ordeal's certificate;
//! - sat: it can fail; the model's witness names a leaf outcome that fails;
//! - neither query has an outcome (a loop that never ends): no claim.
//!
//! Every node is encoded once, with one exception: a `while` / `until`
//! condition that contains no loop is encoded twice (once for the run that
//! lets the body run, once for the run that stops the loop). The query is
//! therefore linear in the size of the right-hand side, whatever its nesting
//! depth.
//!
//! Loops are over-approximated: a later run of a body starts with any
//! status (the first run of a `for` with one item starts with the status
//! before it), a condition that contains a loop may always let the body run,
//! and a loop whose body can end without `exit` may stop after it. More
//! outcomes can only turn a refusal into a plan, never the reverse; the
//! claims stay those of the model.

use kapsel_ast as ast;

use crate::model::{self, Alt, Set};
use crate::status;

/// A leaf of the query, for messages and witnesses.
#[derive(Debug, Clone)]
pub struct LeafReport {
    /// The command's source text.
    pub text: String,
    /// The model entries it reads as (`M01`, ...).
    pub entries: Vec<&'static str>,
    /// Its outcomes, as text.
    pub outcomes: String,
    status_var: String,
    exit_var: String,
}

/// One leaf's outcome in a witness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WitnessLeaf {
    pub text: String,
    pub status: u8,
    pub exited: bool,
}

#[derive(Debug, Clone)]
pub enum Verdict {
    /// Unsat: every outcome is 0, and some outcome exists. `certificate`
    /// is ordeal's `ordeal-cert/v5` bundle for `query`.
    AlwaysZero { certificate: String, sha256: String },
    /// Sat: an outcome that is not 0 (`status`, whether it `exited`, after
    /// `$?` = `input`), with ordeal's value for every leaf. Leaves off the
    /// path that gives it (a branch not taken) hold values that do not
    /// matter. kapsel shows no finding for a kept right-hand side; this is
    /// for tests and callers of [`decide`].
    CanFail {
        status: u8,
        exited: bool,
        input: u8,
        witness: Vec<WitnessLeaf>,
    },
    /// No outcome at all: the right-hand side never ends.
    NoOutcome,
    /// ordeal gave no verdict (an error, unknown, or a limit). KS-R001 fails
    /// closed on it: the right-hand side is refused as undecided.
    Undecided(String),
}

/// The decision about one right-hand side.
#[derive(Debug, Clone)]
pub struct Decision {
    pub verdict: Verdict,
    /// The SMT-LIB query whose `unsat` refuses (`(check-sat)` of "some
    /// outcome is not 0").
    pub query: String,
    pub leaves: Vec<LeafReport>,
}

/// An outcome: a 1-bit "exited" term and an 8-bit status term.
#[derive(Debug, Clone)]
struct Out {
    e: String,
    s: String,
}

const B0: &str = "#b0";
const B1: &str = "#b1";
const Z8: &str = "#x00";

fn hex(v: u8) -> String {
    format!("#x{v:02x}")
}
fn eq(a: &str, b: &str) -> String {
    format!("(= {a} {b})")
}
fn not(a: &str) -> String {
    format!("(not {a})")
}
fn ite(c: &str, a: &str, b: &str) -> String {
    format!("(ite {c} {a} {b})")
}
fn and(v: Vec<String>) -> String {
    match v.len() {
        0 => eq(B0, B0),
        1 => v.into_iter().next().unwrap(),
        _ => format!("(and {})", v.join(" ")),
    }
}
fn or(v: Vec<String>) -> String {
    match v.len() {
        0 => not(&eq(B0, B0)),
        1 => v.into_iter().next().unwrap(),
        _ => format!("(or {})", v.join(" ")),
    }
}
fn implies(a: &str, b: &str) -> String {
    format!("(or (not {a}) {b})")
}
fn exited(o: &Out) -> String {
    eq(&o.e, B1)
}
fn member(t: &str, set: &Set) -> String {
    if *set == Set::ALL {
        return eq(t, t);
    }
    or(set
        .ranges()
        .into_iter()
        .map(|(lo, hi)| {
            if lo == hi {
                eq(t, &hex(lo))
            } else {
                format!("(and (bvule {} {t}) (bvule {t} {}))", hex(lo), hex(hi))
            }
        })
        .collect())
}

struct Enc<'s> {
    src: &'s str,
    decls: Vec<String>,
    asserts: Vec<String>,
    n: usize,
    leaves: Vec<LeafReport>,
}

impl<'s> Enc<'s> {
    fn fresh(&mut self, tag: &str, width: u32) -> String {
        self.n += 1;
        let name = format!("{tag}{}", self.n);
        self.decls
            .push(format!("(declare-fun {name} () (_ BitVec {width}))"));
        name
    }
    fn bv(&mut self, tag: &str) -> String {
        self.fresh(tag, 8)
    }
    fn flag(&mut self, tag: &str) -> String {
        self.fresh(tag, 1)
    }
    fn assert(&mut self, p: String) {
        self.asserts.push(p);
    }
    /// Names an outcome with fresh variables, so terms stay small.
    fn bind(&mut self, e: String, s: String) -> Out {
        let (ev, sv) = (self.flag("e"), self.bv("s"));
        self.assert(eq(&ev, &e));
        self.assert(eq(&sv, &s));
        Out { e: ev, s: sv }
    }
    fn text(&self, span: ast::Span) -> String {
        self.src
            .get(span.start as usize..span.end as usize)
            .unwrap_or("")
            .trim()
            .to_string()
    }

    // ---- leaves ----

    fn simple(&mut self, s: &ast::SimpleCommand, input: &str, known: &[(String, String)]) -> Out {
        let leaf = model::classify(s, known);
        let (ev, sv) = (self.flag("le"), self.bv("ls"));
        let mut alts = Vec::new();
        for a in &leaf.alts {
            alts.push(match a {
                Alt::Returns(set) => and(vec![eq(&ev, B0), member(&sv, set)]),
                Alt::Exits(set) => and(vec![eq(&ev, B1), member(&sv, set)]),
                Alt::ExitsWithPrevious => and(vec![eq(&ev, B1), eq(&sv, input)]),
                Alt::ReturnsOf(script) => {
                    // The capture runs in a subshell: an `exit` there ends
                    // only the capture, whose status it becomes.
                    let sub = self.list(&script.items, input);
                    and(vec![eq(&ev, B0), eq(&sv, &sub.s)])
                }
            });
        }
        self.assert(or(alts));
        self.leaves.push(LeafReport {
            text: self.text(s.span),
            entries: leaf.entries.iter().map(|e| e.id).collect(),
            outcomes: leaf.describe(),
            status_var: sv.clone(),
            exit_var: ev.clone(),
        });
        Out { e: ev, s: sv }
    }

    // ---- composition ----

    fn list(&mut self, items: &[ast::AndOrList], input: &str) -> Out {
        let mut known = Vec::new();
        let mut cur: Option<Out> = None;
        for item in items {
            let start = cur.as_ref().map_or(input.to_string(), |c| c.s.clone());
            let o = self.and_or(item, &start, &known);
            cur = Some(match cur {
                None => o,
                Some(c) => {
                    let ce = exited(&c);
                    self.bind(ite(&ce, B1, &o.e), ite(&ce, &c.s, &o.s))
                }
            });
            status::update_known(&mut known, item);
        }
        cur.unwrap_or(Out {
            e: B0.into(),
            s: input.into(),
        })
    }

    fn and_or(&mut self, item: &ast::AndOrList, input: &str, known: &[(String, String)]) -> Out {
        let mut cur = self.pipeline(&item.first, input, known);
        for (op, p) in &item.rest {
            let next = self.pipeline(p, &cur.s, known);
            let go = match op {
                ast::AndOrOp::And => eq(&cur.s, Z8),
                ast::AndOrOp::Or => not(&eq(&cur.s, Z8)),
            };
            let run = and(vec![eq(&cur.e, B0), go]);
            cur = self.bind(ite(&run, &next.e, &cur.e), ite(&run, &next.s, &cur.s));
        }
        cur
    }

    fn pipeline(&mut self, p: &ast::Pipeline, input: &str, known: &[(String, String)]) -> Out {
        let last = p.commands.last().expect("a pipeline has a stage");
        let o = if p.commands.len() > 1 {
            // Every stage runs in a subshell: an `exit` ends the stage, and
            // its status is the stage's. Only the last stage's status counts
            // (no pipefail), so the others are not encoded.
            let st = self.command(last, input, &[]);
            Out {
                e: B0.into(),
                s: st.s,
            }
        } else {
            self.command(last, input, known)
        };
        #[cfg(test)]
        if model::planted() == model::Plant::NegationIgnored {
            return o;
        }
        if !p.negated {
            return o;
        }
        // `!` turns 0 into 1 and anything else into 0; an exit passes by.
        let ex = exited(&o);
        let z = eq(&o.s, Z8);
        self.bind(o.e.clone(), ite(&ex, &o.s, &ite(&z, "#x01", Z8)))
    }

    fn command(&mut self, c: &ast::Command, input: &str, known: &[(String, String)]) -> Out {
        match c {
            ast::Command::Simple(s) => self.simple(s, input, known),
            ast::Command::Brace(g) => self.list(&g.body, input),
            ast::Command::If(i) => self.if_cmd(i, input),
            ast::Command::Case(k) => self.case_cmd(k, input),
            ast::Command::For(f) => self.for_loop(f, input),
            ast::Command::While(w) => self.while_loop(w, input),
        }
    }

    /// `if`: the first condition runs with the status before it, each later
    /// one with the status of the one before (not 0), a body with its
    /// condition's (0), `else` with the last condition's. The status is the
    /// taken branch's, or 0 when none is taken.
    fn if_cmd(&mut self, i: &ast::IfCmd, input: &str) -> Out {
        let mut steps = Vec::new();
        let mut prev = input.to_string();
        for b in &i.branches {
            let c = self.list(&b.condition, &prev);
            let body = self.list(&b.body, &c.s);
            prev = c.s.clone();
            steps.push((c, body));
        }
        let mut out = match &i.else_body {
            Some(e) => self.list(e, &prev),
            None => Out {
                e: B0.into(),
                s: Z8.into(),
            },
        };
        for (c, body) in steps.into_iter().rev() {
            let ce = exited(&c);
            let taken = eq(&c.s, Z8);
            let e = ite(&ce, B1, &ite(&taken, &body.e, &out.e));
            let s = ite(&ce, &c.s, &ite(&taken, &body.s, &out.s));
            out = self.bind(e, s);
        }
        out
    }

    /// `case`: any clause may be taken, or none (status 0). A `$(...)` in
    /// the word or a pattern sets the status before a body runs.
    fn case_cmd(&mut self, k: &ast::CaseCmd, input: &str) -> Out {
        let words: Vec<&ast::Word> = std::iter::once(&k.word)
            .chain(k.clauses.iter().flat_map(|c| c.patterns.iter()))
            .collect();
        let start = if words.iter().any(|w| crate::has_command_subst(w)) {
            self.bv("h")
        } else {
            input.to_string()
        };
        let bodies: Vec<Out> = k
            .clauses
            .iter()
            .map(|c| {
                if c.body.is_empty() {
                    Out {
                        e: B0.into(),
                        s: Z8.into(),
                    }
                } else {
                    self.list(&c.body, &start)
                }
            })
            .collect();
        let pick = self.bv("k");
        let mut out = Out {
            e: B0.into(),
            s: Z8.into(),
        };
        for (n, b) in bodies.into_iter().enumerate().rev() {
            let this = eq(&pick, &hex(n.min(255) as u8));
            out = self.bind(ite(&this, &b.e, &out.e), ite(&this, &b.s, &out.s));
        }
        self.expansions(words.into_iter(), out)
    }

    /// An expansion that can fail in `words` (evaluated before the
    /// command) adds "exits 2" (the model's M27).
    fn expansions<'w>(&mut self, mut words: impl Iterator<Item = &'w ast::Word>, o: Out) -> Out {
        if !words.any(status::word_may_fail) {
            return o;
        }
        let f = self.flag("x");
        let fe = eq(&f, B1);
        self.bind(ite(&fe, B1, &o.e), ite(&fe, "#x02", &o.s))
    }

    /// `for`: the body runs once per item. With exactly one item it starts
    /// with the status before the loop; otherwise with any status (a later
    /// run starts with the body's own).
    fn for_loop(&mut self, f: &ast::ForLoop, input: &str) -> Out {
        let ran = self.flag("ran");
        if status::no_items(f) {
            self.assert(eq(&ran, B0));
        } else if status::some_item(f) {
            self.assert(eq(&ran, B1));
        }
        let start = if status::one_item(f) {
            input.to_string()
        } else {
            self.bv("h")
        };
        let body = self.list(&f.body, &start);
        let r = eq(&ran, B1);
        let o = self.bind(ite(&r, &body.e, B0), ite(&r, &body.s, Z8));
        self.expansions(f.items.iter(), o)
    }

    /// `while` / `until`. Either the body never runs (the first run of the
    /// condition exits or stops the loop: status 0), or it runs: some run of
    /// the condition let it (`go`), and the last run of the body either
    /// exits, or ends and the next run of the condition exits or stops the
    /// loop (status: the body's).
    fn while_loop(&mut self, w: &ast::WhileLoop, input: &str) -> Out {
        let cont = |s: &str| {
            if w.until { not(&eq(s, Z8)) } else { eq(s, Z8) }
        };
        let stop = |s: &str| {
            if w.until { eq(s, Z8) } else { not(&eq(s, Z8)) }
        };
        let ran = self.flag("ran");
        let r = eq(&ran, B1);
        // The run of the condition that let the body run: its own copy, with
        // any status before it, unless the condition holds a loop (then the
        // body is assumed to run).
        let body_start = if contains_loop(&w.condition) {
            if w.until {
                let h = self.bv("h");
                self.assert(not(&eq(&h, Z8)));
                h
            } else {
                Z8.to_string()
            }
        } else {
            let h = self.bv("h");
            let go = self.list(&w.condition, &h);
            self.assert(implies(&r, &and(vec![eq(&go.e, B0), cont(&go.s)])));
            go.s
        };
        let body = self.list(&w.body, &body_start);
        let bx = self.flag("bx");
        let b = eq(&bx, B1);
        self.assert(implies(&and(vec![r.clone(), b.clone()]), &exited(&body)));
        self.assert(implies(&and(vec![r.clone(), not(&b)]), &eq(&body.e, B0)));
        // The run of the condition that ends the loop: the first one (the
        // body never ran) or the one after the body's last run.
        let last_start = ite(&r, &body.s, input);
        let last_start = {
            let v = self.bv("c");
            self.assert(eq(&v, &last_start));
            v
        };
        let end = self.list(&w.condition, &last_start);
        let needed = or(vec![not(&r), not(&b)]);
        self.assert(implies(&needed, &or(vec![exited(&end), stop(&end.s)])));
        let ee = exited(&end);
        let e = ite(&r, &ite(&b, B1, &end.e), &end.e);
        let s = ite(
            &r,
            &ite(&b, &body.s, &ite(&ee, &end.s, &body.s)),
            &ite(&ee, &end.s, Z8),
        );
        self.bind(e, s)
    }
}

fn contains_loop(items: &[ast::AndOrList]) -> bool {
    items.iter().any(|i| {
        std::iter::once(&i.first)
            .chain(i.rest.iter().map(|(_, p)| p))
            .flat_map(|p| p.commands.iter())
            .any(|c| match c {
                ast::Command::For(_) | ast::Command::While(_) => true,
                ast::Command::Simple(_) => false,
                ast::Command::Brace(g) => contains_loop(&g.body),
                ast::Command::If(i) => i.lists().into_iter().any(contains_loop),
                ast::Command::Case(k) => k.clauses.iter().any(|c| contains_loop(&c.body)),
            })
    })
}

/// The query text: declarations, the composition, and the goal. No source
/// text goes into it: `about` is built by the caller from fixed words and
/// numbers only (the right-hand side's byte span), so nothing in the script
/// can end the comment and be read as SMT-LIB.
fn script(enc: &Enc<'_>, goal: &[String], about: &str) -> String {
    debug_assert!(!about.contains(['\n', '\r']));
    let mut out = String::new();
    out.push_str(&format!("; kapsel KS-R001 (REQ-KS-029): {about}\n"));
    out.push_str("(set-logic QF_BV)\n");
    for d in &enc.decls {
        out.push_str(d);
        out.push('\n');
    }
    for a in enc.asserts.iter().chain(goal) {
        out.push_str(&format!("(assert {a})\n"));
    }
    out.push_str("(check-sat)\n");
    out
}

enum Solved {
    Unsat(String),
    Sat(Vec<(String, u128)>),
    Other(String),
}

fn solve(text: &str, claim: &str) -> Solved {
    use ordeal::query::TermCheckResult;
    #[cfg(test)]
    if crate::model::planted() == crate::model::Plant::SolverError {
        return Solved::Other("planted solver error".into());
    }
    match ordeal::smtlib::solve_str_with_term(text) {
        Ok((Some(TermCheckResult::Unsat(cert)), _)) => {
            match ordeal::EchoCertificate::new(ordeal::EchoSubject::Unsat(cert)) {
                Ok(echo) => {
                    let attests = ordeal::cert_bundle::Attests {
                        kind: "qf_bv_validity".into(),
                        claim: claim.into(),
                        standards: vec![],
                    };
                    Solved::Unsat(echo.to_cert_v5(&attests))
                }
                Err(e) => Solved::Other(format!("no certificate: {e:?}")),
            }
        }
        Ok((Some(TermCheckResult::Sat(c)), _)) => Solved::Sat(c.query.witness.model.assignments),
        other => Solved::Other(format!("{other:?}")),
    }
}

/// Whether some outcome exists (the same composition, no goal): Ok(true)
/// on sat, Ok(false) on unsat (proven: no outcome), Err on anything else.
fn some_outcome(text: &str) -> Result<bool, String> {
    use ordeal::query::TermCheckResult;
    #[cfg(test)]
    if crate::model::planted() == crate::model::Plant::SolverErrorOnOutcome {
        return Err("planted solver error".into());
    }
    match ordeal::smtlib::solve_str_with_term(text) {
        Ok((Some(TermCheckResult::Sat(_)), _)) => Ok(true),
        Ok((Some(TermCheckResult::Unsat(_)), _)) => Ok(false),
        other => Err(format!("{other:?}")),
    }
}

/// Decides the right-hand side `p` of `||` in `src`.
pub fn decide(p: &ast::Pipeline, src: &str) -> Decision {
    let mut enc = Enc {
        src,
        decls: Vec::new(),
        asserts: Vec::new(),
        n: 0,
        leaves: Vec::new(),
    };
    // `$?` before the right-hand side: the left-hand side failed.
    enc.decls
        .push("(declare-fun st0 () (_ BitVec 8))".to_string());
    let out = enc.pipeline(p, "st0", &[]);
    // The site by byte span only: source text never enters the query or the
    // certificate's claim.
    let site = format!(
        "the right-hand side at bytes {}..{}",
        p.span.start, p.span.end
    );
    let failed = not(&eq("st0", Z8));
    let claim = format!(
        "after a status other than 0, {site} ends with status 0 in every outcome of the \
         kapsel status model"
    );
    let query = script(
        &enc,
        &[failed.clone(), not(&eq(&out.s, Z8))],
        &format!("can {site} end with a status other than 0?"),
    );
    let verdict = match solve(&query, &claim) {
        Solved::Unsat(certificate) => {
            let any = script(&enc, &[failed], &format!("does {site} end at all?"));
            match some_outcome(&any) {
                Ok(true) => {
                    let sha256 = crate::sha256_hex(&certificate);
                    Verdict::AlwaysZero {
                        certificate,
                        sha256,
                    }
                }
                Ok(false) => Verdict::NoOutcome,
                Err(e) => Verdict::Undecided(e),
            }
        }
        Solved::Sat(m) => {
            let get = |v: &str| m.iter().find(|(n, _)| n == v).map_or(0, |(_, x)| *x);
            let witness = enc
                .leaves
                .iter()
                .map(|l| WitnessLeaf {
                    text: l.text.clone(),
                    status: get(&l.status_var) as u8,
                    exited: get(&l.exit_var) == 1,
                })
                .collect();
            Verdict::CanFail {
                status: get(&out.s) as u8,
                exited: get(&out.e) == 1,
                input: get("st0") as u8,
                witness,
            }
        }
        Solved::Other(e) => Verdict::Undecided(e),
    };
    Decision {
        verdict,
        query,
        leaves: enc.leaves,
    }
}
