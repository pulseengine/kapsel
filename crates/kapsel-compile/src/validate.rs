//! Translation validator, run on every compile.
//!
//! Two skeletons are built and compared:
//!
//! - **derived:** decode the finished component with wasmparser, find the core
//!   module that exports `run`, and walk `run`'s operators with a small
//!   abstract interpreter. Host imports are identified by their import name,
//!   not by the compiler's index constants. Each host call becomes an event
//!   with its arguments read back from the data segment (argv, assignments,
//!   redirects rendered as text) and its stdin/stdout traced to the `pipe()`
//!   call that produced the handle. Control structures become events too,
//!   and so does what decides them: the condition of every `if` and `br_if`,
//!   the depth of every branch, every value stored into the status or a loop
//!   local, the value given to `set-status` and the status returned.
//! - **expected:** walk the plan and write down the events its semantics
//!   require, without using the lowering code.
//!
//! Any difference is `KC-900 validator-mismatch`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use kapsel_plan::{
    ARITH_MAX_DEPTH, AndOrOp, Arith, ArithOp, PAndOr, PIfBranch, PPart, PPipeline, PRedirect,
    PRedirectTarget, PStage, PWord, Plan,
};
use wasmparser::{
    ComponentExternalKind, DataKind, ExternalKind, Imports, Operator, Parser, Payload, TypeRef,
    ValType, Validator, WasmFeatures,
};

use crate::layout::{
    ARITH_FAULT_DIV_OVERFLOW, ARITH_FAULT_DIV_ZERO, ARITH_FAULT_SHIFT, ARITH_RET_DISC,
    ARITH_RET_SIZE, ARITH_RET_VALUE, DATA_BASE, PAGE, RET_AREA, RET_AREA_SIZE, pages_for,
};
use crate::layout::{ASSIGN_SIZE, PART_SIZE, REDIRECT_SIZE, WORD_SIZE};
use crate::lower::{IMPORTS, arith_shape, param_op_index, redirect_op_index};
use crate::{CompileError, HOST_INTERFACE, code};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Io {
    Session,
    Pipe(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ev {
    /// `pipe()`; pipes are numbered in code order.
    Pipe(u32),
    /// `site(id)` naming the next call's command.
    Site(u32),
    Call {
        argv: Vec<String>,
        assignments: Vec<(String, String)>,
        redirects: Vec<String>,
        stdin: Io,
        stdout: Io,
    },
    SetVar(String, String),
    /// `set-status(value)`.
    SetStatus(String),
    ExpandList(Vec<String>),
    /// `case-match(subject, patterns)`.
    CaseMatch(Rc<str>, Vec<String>),
    /// `param(name, op, word)`; its handle is numbered with the pipes.
    Param(String, u32, String, u32),
    /// `bind-item(name, list, index)`.
    BindItem(String, String, String),
    /// A pipe handle stored into a captured-part slot.
    StoreCapture(u32),
    /// `local.set` of the status (`s`) or of another local that is neither
    /// a handle nor an arithmetic value (`l0`, `l1`, ... in the order they
    /// are first stored), with the value.
    Store(String, String),
    Block,
    Loop,
    /// An `if` with its condition.
    IfOn(String),
    /// `br` that stays inside its scope, with its depth.
    Br(u32),
    /// `br_if`, with its depth and condition.
    BrIf(u32, String),
    /// `arith-get(name)`.
    ArithGet(String),
    /// `arith-set(name, value)`.
    ArithSet(String, String),
    /// `i64.div_s` or `i64.rem_s`, with its value: it traps on operands its
    /// checks were to refuse, so it belongs after them.
    Divide(String),
    /// `arith-fail(fault)`.
    ArithFail(u32),
    /// `arith-text(value)`; its handle is numbered with the pipes.
    ArithText(String, u32),
    /// A `$(( ))` the compiler declines (KD-12); never derived.
    ArithDeclined,
    Else,
    End,
    /// `return` with the plan's exit status.
    Return(String),
    ScopePush,
    ScopePop,
    /// A `br` to the end of the innermost open scope's block. The status it
    /// leaves is the `Store` right before it.
    ExitScope,
}

fn mismatch(msg: impl Into<String>) -> CompileError {
    CompileError::new(code::VALIDATOR, "component", None, msg)
}

/// Checks a component against the plan it was compiled from. [`crate::compile`]
/// makes the same check on every compilation; this is public so tools and
/// tests can check a component they hold. A plan the compiler declines is refused with the
/// compiler's code: no component is right for it.
pub fn validate(plan: &Plan, component: &[u8]) -> Result<(), CompileError> {
    crate::lower_core(plan)?;
    validate_lowered(plan, component)
}

/// [`validate`] for a plan the compiler has just lowered.
pub(crate) fn validate_lowered(plan: &Plan, component: &[u8]) -> Result<(), CompileError> {
    let mut ex = Expected::default();
    ex.list(&plan.body, Io::Session, Io::Session);
    ex.evs.push(Ev::End);
    let expected = ex.evs;
    let (derived, core) = derive(component, &expected)?;
    if derived != expected {
        let i = derived
            .iter()
            .zip(&expected)
            .take_while(|(a, b)| a == b)
            .count();
        return Err(mismatch(format!(
            "skeleton differs at event {i} of {}: component has {}, plan needs {}",
            expected.len(),
            short(derived.get(i)),
            short(expected.get(i)),
        )));
    }
    // The events are those of one core module. That the component runs that
    // module's `run`, on its memory, with the host's functions under their own
    // names, is settled by building the component around it again.
    if crate::component_of(core.to_vec())? != component {
        return Err(mismatch(
            "the component around the core module is not the compiler's",
        ));
    }
    Ok(())
}

/// An event for a message, cut to a readable length.
fn short(e: Option<&Ev>) -> String {
    let t = format!("{e:?}");
    match t.char_indices().nth(400) {
        Some((i, _)) => format!("{}...", &t[..i]),
        None => t,
    }
}

// ---- rendering (shared by both sides; it is formatting only) -----------------

/// Text from the plan or the module is escaped and in quotes, so no text
/// renders like another kind of part, and parts stay apart when joined.
fn render_part(kind: u8, text: &str, quoted: bool, capture: Option<u32>) -> String {
    let body = match kind {
        0 => format!("{text:?}"),
        1 => format!("${{{text:?}}}"),
        2 => format!("<glob {text:?}>"),
        _ => match capture {
            Some(k) => format!("$(#{k})"),
            None => "$(unset)".to_owned(),
        },
    };
    if quoted {
        format!("quoted({body})")
    } else {
        body
    }
}

fn render_redirect(fd: u32, op: u8, target: &str, target_fd: u32) -> String {
    format!("{fd} op{op} [{target}] &{target_fd}")
}

// ---- expected skeleton from the plan ----------------------------------------

#[derive(Default)]
struct Expected {
    evs: Vec<Ev>,
    pipes: u32,
    /// Subshell scopes open at this point of the plan.
    scopes: u32,
    /// Command nodes seen so far, in pre-order: the next command's site id.
    commands: u32,
    /// Locals named so far (see `Ev::Store`).
    locals: u32,
    /// Host `call`s, `expand-list`s, `case-match`es and `arith-get`s so far.
    calls: u32,
    lists: u32,
    cases: u32,
    gets: u32,
}

/// The status local, in both skeletons.
const STATUS: &str = "s";

impl Expected {
    fn store(&mut self, local: &str, value: impl Into<String>) {
        self.evs.push(Ev::Store(local.to_owned(), value.into()));
    }

    /// Stores `value` into a local not used before; returns its name.
    fn fresh(&mut self, value: impl Into<String>) -> String {
        let l = format!("l{}", self.locals);
        self.locals += 1;
        self.store(&l, value);
        l
    }

    fn scoped(&mut self, body: impl FnOnce(&mut Self)) {
        self.evs.extend([Ev::ScopePush, Ev::Block]);
        self.scopes += 1;
        body(self);
        self.scopes -= 1;
        self.evs.extend([Ev::End, Ev::ScopePop]);
    }

    fn pipe(&mut self) -> u32 {
        let k = self.pipes;
        self.pipes += 1;
        self.evs.push(Ev::Pipe(k));
        k
    }

    fn list(&mut self, list: &[PAndOr], stdin: Io, stdout: Io) {
        for ao in list {
            self.pipeline(&ao.first, stdin, stdout);
            for (op, p) in &ao.rest {
                // POSIX 2.9.3: `&&` runs the next pipeline on status 0,
                // `||` on any other.
                self.evs.push(Ev::IfOn(match op {
                    AndOrOp::And => succeeded(),
                    AndOrOp::Or => STATUS.to_owned(),
                }));
                self.pipeline(p, stdin, stdout);
                self.evs.push(Ev::End);
            }
        }
    }

    fn pipeline(&mut self, p: &PPipeline, stdin: Io, stdout: Io) {
        let n = p.stages.len();
        let pipes: Vec<Io> = (1..n).map(|_| Io::Pipe(self.pipe())).collect();
        for (i, s) in p.stages.iter().enumerate() {
            let sin = if i == 0 { stdin } else { pipes[i - 1] };
            let sout = if i + 1 == n { stdout } else { pipes[i] };
            if n >= 2 {
                self.scoped(|ex| ex.stage(s, sin, sout));
            } else {
                self.stage(s, sin, sout);
            }
        }
        if p.negated {
            self.store(STATUS, succeeded());
        }
        self.evs.push(Ev::SetStatus(STATUS.to_owned()));
    }

    /// Runs the captures of `words` in order; returns their pipe numbers.
    fn captures<'a>(&mut self, words: impl Iterator<Item = &'a PWord>, stdin: Io) -> Vec<u32> {
        let mut ids = Vec::new();
        for w in words {
            for p in &w.parts {
                match p {
                    PPart::Capture { body, .. } => {
                        let k = self.pipe();
                        self.scoped(|ex| ex.list(body, stdin, Io::Pipe(k)));
                        self.evs.push(Ev::StoreCapture(k));
                        ids.push(k);
                    }
                    PPart::Param {
                        name, op, word: w, ..
                    } => {
                        // KC-R27: the handle, then the `:?` exit check.
                        let k = self.pipes;
                        self.pipes += 1;
                        let mut none = Vec::new().into_iter();
                        let w = word(w, &mut none);
                        self.evs
                            .push(Ev::Param(name.clone(), param_op_index(*op), w, k));
                        // POSIX 2.6.2: `:?` / `?` exits with status 2.
                        self.evs.push(Ev::IfOn(format!("(eqz32 pipe#{k})")));
                        self.exit("2");
                        self.evs.extend([Ev::End, Ev::StoreCapture(k)]);
                        ids.push(k);
                    }
                    PPart::Arith { expr, .. } => {
                        // KC-R28: the expression's events, then its text
                        // into a pipe stored in the slot.
                        if arith_shape(expr).is_err() {
                            self.evs.push(Ev::ArithDeclined);
                            continue;
                        }
                        let v = self.arith(expr);
                        let k = self.pipes;
                        self.pipes += 1;
                        self.evs.extend([Ev::ArithText(v, k), Ev::StoreCapture(k)]);
                        ids.push(k);
                    }
                    _ => {}
                }
            }
        }
        ids
    }

    fn stage(&mut self, s: &PStage, stdin: Io, stdout: Io) {
        // A command is numbered before the `$(...)` bodies in its words.
        let site = self.commands;
        if matches!(s, PStage::Call(_)) {
            self.commands += 1;
        }
        match s {
            PStage::Call(c) if c.tool.is_some() || !c.redirects.is_empty() => {
                // No tool but redirects (`X=1 > f`): the assignments persist
                // (`set-var` each, in order), then `:` performs the redirects.
                let persist = c.tool.is_none();
                let colon = [PWord::literal(":")];
                let argv_words: &[PWord] = if persist { &colon } else { &c.argv };
                let words = argv_words
                    .iter()
                    .chain(c.redirects.iter().filter_map(redirect_word))
                    .chain(c.assignments.iter().map(|(_, w)| w));
                let ids = self.captures(words, stdin);
                let captured = argv_words
                    .iter()
                    .chain(c.redirects.iter().filter_map(redirect_word))
                    .chain(c.assignments.iter().map(|(_, w)| w))
                    .flat_map(|w| &w.parts)
                    .any(|p| matches!(p, PPart::Capture { body, .. } if !body.is_empty()));
                let mut ids = ids.into_iter();
                let argv = argv_words.iter().map(|w| word(w, &mut ids)).collect();
                let redirects = c.redirects.iter().map(|r| redirect(r, &mut ids)).collect();
                let assigned: Vec<(String, String)> = c
                    .assignments
                    .iter()
                    .map(|(n, w)| (n.clone(), word(w, &mut ids)))
                    .collect();
                // KC-R23: the last capture's status, kept across the call. An
                // empty `$()` runs nothing and has no status.
                let kept = (persist && captured).then(|| self.fresh(STATUS));
                let assignments = if persist {
                    for (n, v) in assigned {
                        self.evs.push(Ev::SetVar(n, v));
                    }
                    Vec::new()
                } else {
                    assigned
                };
                self.evs.push(Ev::Site(site));
                self.evs.push(Ev::Call {
                    argv,
                    assignments,
                    redirects,
                    stdin,
                    stdout,
                });
                self.store(STATUS, format!("call#{}", self.calls));
                self.calls += 1;
                // KC-R20 / KC-R21: `exit n` answers 256 + n and ends the
                // scope or the plan with status n.
                self.evs.push(Ev::IfOn(format!("(ge_u32 {STATUS} 256)")));
                self.exit(&format!("(sub32 {STATUS} 256)"));
                self.evs.push(Ev::End);
                // KC-R23: with no command name, a call that succeeded takes
                // the last capture's status.
                if let Some(kept) = kept {
                    self.evs.push(Ev::IfOn(succeeded()));
                    self.store(STATUS, kept);
                    self.evs.push(Ev::End);
                }
            }
            PStage::Call(c) => {
                // Status 0, or the last capture's (POSIX 2.9.1).
                self.store(STATUS, "0");
                let ids = self.captures(c.assignments.iter().map(|(_, w)| w), stdin);
                let mut ids = ids.into_iter();
                for (n, w) in &c.assignments {
                    let v = word(w, &mut ids);
                    self.evs.push(Ev::SetVar(n.clone(), v));
                }
            }
            PStage::For { var, items, body } => {
                let ids = self.captures(items.iter(), stdin);
                let mut ids = ids.into_iter();
                let items = items.iter().map(|w| word(w, &mut ids)).collect();
                self.evs.push(Ev::ExpandList(items));
                let list = self.fresh(format!("items#{}.ptr", self.lists));
                let count = self.fresh(format!("items#{}.len", self.lists));
                self.lists += 1;
                let idx = self.fresh("0");
                let last = self.fresh("0");
                self.evs.extend([
                    Ev::Block,
                    Ev::Loop,
                    Ev::BrIf(1, format!("(ge_u32 {idx} {count})")),
                    Ev::BindItem(var.clone(), list, idx.clone()),
                ]);
                self.list(body, stdin, stdout);
                self.store(&last, STATUS);
                self.store(&idx, format!("(add32 {idx} 1)"));
                self.evs.extend([Ev::Br(0), Ev::End, Ev::End]);
                self.store(STATUS, last);
            }
            PStage::While {
                until,
                condition,
                body,
            } => {
                // The last body's status, 0 when it never ran.
                let last = self.fresh("0");
                self.evs.extend([Ev::Block, Ev::Loop]);
                self.list(condition, stdin, stdout);
                // `while` leaves on a status other than 0, `until` on 0.
                let leave = if *until {
                    succeeded()
                } else {
                    STATUS.to_owned()
                };
                self.evs.push(Ev::BrIf(1, leave));
                self.list(body, stdin, stdout);
                self.store(&last, STATUS);
                self.evs.extend([Ev::Br(0), Ev::End, Ev::End]);
                self.store(STATUS, last);
            }
            PStage::If {
                branches,
                else_body,
            } => self.if_chain(branches, else_body.as_deref(), stdin, stdout),
            PStage::Brace { body } => self.list(body, stdin, stdout),
            PStage::Case { word: w, clauses } => {
                let ids = self.captures(std::iter::once(w), stdin);
                let mut ids = ids.into_iter();
                let subject: Rc<str> = word(w, &mut ids).into();
                for c in clauses {
                    let mut ids = self.captures(c.patterns.iter(), stdin).into_iter();
                    let pats = c.patterns.iter().map(|p| word(p, &mut ids)).collect();
                    self.evs.push(Ev::CaseMatch(subject.clone(), pats));
                    self.evs.push(Ev::IfOn(format!("case#{}", self.cases)));
                    self.cases += 1;
                    if c.body.is_empty() {
                        self.store(STATUS, "0");
                    }
                    self.list(&c.body, stdin, stdout);
                    self.evs.push(Ev::Else);
                }
                // No clause matched.
                self.store(STATUS, "0");
                self.evs.extend(clauses.iter().map(|_| Ev::End));
            }
        }
    }

    /// The exit path: the innermost scope, or the plan, ends with `status`.
    fn exit(&mut self, status: &str) {
        if self.scopes > 0 {
            self.store(STATUS, status);
            self.evs.push(Ev::ExitScope);
        } else {
            self.evs.push(Ev::Return(status.to_owned()));
        }
    }

    /// An error check: when `cond` holds, `arith-fail(fault)` and exit 2.
    fn arith_check(&mut self, cond: String, fault: u32) {
        self.evs.extend([Ev::IfOn(cond), Ev::ArithFail(fault)]);
        // POSIX 2.8.1: an expansion error exits with 2.
        self.exit("2");
        self.evs.push(Ev::End);
    }

    /// The events of evaluating `e` (POSIX 2.6.4, signed 64-bit, with the
    /// errors as KC-R28 states them) and its value as a term. Operands are
    /// evaluated left to right; `&&`, `||` and `?:` evaluate only the operand
    /// that decides; a variable that is not a number exits 2. Depth is
    /// bounded by `arith_shape`, checked before this runs.
    fn arith(&mut self, e: &Arith) -> String {
        match e {
            Arith::Num { value } => value.to_string(),
            Arith::Var { name } => self.arith_var(name),
            Arith::Unary { op, arg } => {
                let a = self.arith(arg);
                match op {
                    ArithOp::Neg => format!("(sub 0 {a})"),
                    ArithOp::Not => format!("(ext (eqz {a}))"),
                    ArithOp::BitNot => format!("(xor {a} -1)"),
                    _ => a,
                }
            }
            Arith::Binary {
                op: op @ (ArithOp::And | ArithOp::Or),
                lhs,
                rhs,
            } => {
                let a = self.arith(lhs);
                let (cond, short) = if *op == ArithOp::And {
                    (format!("(eqz {a})"), "0")
                } else {
                    (format!("(not (eqz {a}))"), "1")
                };
                self.evs.extend([Ev::IfOn(cond.clone()), Ev::Else]);
                let b = self.arith(rhs);
                self.evs.push(Ev::End);
                format!("(if {cond} {short} (ext (ne {b} 0)))")
            }
            Arith::Binary { op, lhs, rhs } => {
                let a = self.arith(lhs);
                let b = self.arith(rhs);
                self.arith_op(*op, a, b)
            }
            Arith::Cond { cond, then, other } => {
                let c = self.arith(cond);
                let c = format!("(ne {c} 0)");
                self.evs.push(Ev::IfOn(c.clone()));
                let t = self.arith(then);
                self.evs.push(Ev::Else);
                let o = self.arith(other);
                self.evs.push(Ev::End);
                format!("(if {c} {t} {o})")
            }
            Arith::Assign { name, op, value } => {
                let v = match op {
                    Some(op) => {
                        // sh evaluates the value, then reads the name.
                        let v = self.arith(value);
                        let old = self.arith_var(name);
                        self.arith_op(*op, old, v)
                    }
                    None => self.arith(value),
                };
                self.evs.push(Ev::ArithSet(name.clone(), v.clone()));
                v
            }
        }
    }

    fn arith_var(&mut self, name: &str) -> String {
        self.evs.extend([
            Ev::ArithGet(name.to_owned()),
            Ev::IfOn(format!("(not (some#{}))", self.gets)),
        ]);
        // POSIX 2.8.1: an expansion error exits with 2.
        self.exit("2");
        self.evs.push(Ev::End);
        self.gets += 1;
        get_term(name, self.gets - 1)
    }

    fn arith_op(&mut self, op: ArithOp, a: String, b: String) -> String {
        let f = |name: &str| format!("({name} {a} {b})");
        let cmp = |name: &str| format!("(ext ({name} {a} {b}))");
        match op {
            ArithOp::Add => f("add"),
            ArithOp::Sub => f("sub"),
            ArithOp::Mul => f("mul"),
            ArithOp::Div | ArithOp::Rem => {
                self.arith_check(format!("(eqz {b})"), ARITH_FAULT_DIV_ZERO);
                self.arith_check(
                    format!("(and32 (eq {a} {}) (eq {b} -1))", i64::MIN),
                    ARITH_FAULT_DIV_OVERFLOW,
                );
                let v = f(if op == ArithOp::Div { "div_s" } else { "rem_s" });
                self.evs.push(Ev::Divide(v.clone()));
                v
            }
            ArithOp::Shl | ArithOp::Shr => {
                self.arith_check(format!("(ge_u {b} 64)"), ARITH_FAULT_SHIFT);
                f(if op == ArithOp::Shl { "shl" } else { "shr_s" })
            }
            ArithOp::Lt => cmp("lt_s"),
            ArithOp::Le => cmp("le_s"),
            ArithOp::Gt => cmp("gt_s"),
            ArithOp::Ge => cmp("ge_s"),
            ArithOp::Eq => cmp("eq"),
            ArithOp::Ne => cmp("ne"),
            ArithOp::BitAnd => f("and"),
            ArithOp::BitXor => f("xor"),
            ArithOp::BitOr => f("or"),
            // `arith_shape` declines these as binary operators.
            _ => "(declined)".into(),
        }
    }

    /// Each branch: its condition, then `if` (status 0) its body, `else` the
    /// rest of the chain or the `else` body.
    fn if_chain(
        &mut self,
        branches: &[PIfBranch],
        else_body: Option<&[PAndOr]>,
        stdin: Io,
        stdout: Io,
    ) {
        for b in branches {
            self.list(&b.condition, stdin, stdout);
            self.evs.push(Ev::IfOn(succeeded()));
            self.list(&b.body, stdin, stdout);
            self.evs.push(Ev::Else);
        }
        if let Some(e) = else_body {
            self.list(e, stdin, stdout);
        } else {
            // No branch taken and no `else`: status 0.
            self.store(STATUS, "0");
        }
        self.evs.extend(branches.iter().map(|_| Ev::End));
    }
}

/// The condition "the status is 0".
fn succeeded() -> String {
    format!("(eqz32 {STATUS})")
}

/// The value the `n`th `arith-get` of the module read for `name`. Numbered,
/// so a read before an assignment is not taken for one after it.
fn get_term(name: &str, n: u32) -> String {
    format!("${name}#{n}")
}

fn redirect_word(r: &PRedirect) -> Option<&PWord> {
    match &r.target {
        PRedirectTarget::Word { word } | PRedirectTarget::Heredoc { body: word } => Some(word),
        PRedirectTarget::Fd { .. } => None,
    }
}

fn word(w: &PWord, ids: &mut impl Iterator<Item = u32>) -> String {
    w.parts
        .iter()
        .map(|p| match p {
            PPart::Lit { text, quoted } => render_part(0, text, *quoted, None),
            PPart::Var { name, quoted } => render_part(1, name, *quoted, None),
            PPart::Glob { pattern } => render_part(2, pattern, false, None),
            PPart::Capture { quoted, .. }
            | PPart::Param { quoted, .. }
            | PPart::Arith { quoted, .. } => render_part(3, "", *quoted, ids.next()),
        })
        .collect()
}

fn redirect(r: &PRedirect, ids: &mut impl Iterator<Item = u32>) -> String {
    let (target, tfd) = match &r.target {
        PRedirectTarget::Word { word: w } | PRedirectTarget::Heredoc { body: w } => {
            (word(w, ids), 0)
        }
        PRedirectTarget::Fd { fd } => (String::new(), *fd),
    };
    render_redirect(r.fd, redirect_op_index(&r.op), &target, tfd)
}

// ---- derived skeleton from the component ------------------------------------

#[derive(Debug, Clone)]
enum Val {
    Const(u32),
    Pipe(u32),
    /// An arithmetic value (i64, or an i32 condition), as a term in
    /// `syms`.
    Sym(u32),
    /// Any other i32, as a term over constants, host results and the locals
    /// `Ev::Store` names.
    Int(String),
}

impl Val {
    fn text(&self, syms: &[String]) -> String {
        match self {
            Val::Const(c) => c.to_string(),
            Val::Pipe(k) => format!("pipe#{k}"),
            Val::Sym(i) => syms[*i as usize].clone(),
            Val::Int(t) => t.clone(),
        }
    }

    /// Whether the term reads the local named `l`.
    fn reads(&self, l: &str) -> bool {
        matches!(self, Val::Int(t) if t.split([' ', '(', ')']).any(|w| w == l))
    }
}

/// The main module's memory as it is when `run` starts.
struct Memory {
    /// The bytes up to the end of the data segment.
    data: Vec<u8>,
    /// Size of the memory in bytes.
    size: u64,
    /// The bytes read as arguments: start and longest length.
    read: RefCell<BTreeMap<u32, u32>>,
    /// Text that may still be read, counted as bytes and as rendered: twice
    /// the plan's own. A small module can point at one text many times.
    budget: Cell<usize>,
}

impl Memory {
    fn bytes(&self, p: u32, n: u32) -> Result<&[u8], CompileError> {
        let mut read = self.read.borrow_mut();
        let longest = read.entry(p).or_default();
        *longest = n.max(*longest);
        drop(read);
        self.data
            .get(p as usize..p as usize + n as usize)
            .ok_or_else(|| {
                mismatch(format!(
                    "argument data {p}+{n} lies outside the data segment"
                ))
            })
    }
    /// A `list<T>` argument the host will accept: aligned, inside the memory.
    fn list(&self, p: u32, n: u32, stride: u32) -> Result<(), CompileError> {
        if !p.is_multiple_of(4) || u64::from(p) + u64::from(n) * u64::from(stride) > self.size {
            return Err(mismatch(format!(
                "list of {n} at {p} is misaligned or outside the memory"
            )));
        }
        Ok(())
    }
    fn charge(&self, n: usize) -> Result<(), CompileError> {
        let left = self.budget.get().checked_sub(n);
        self.budget
            .set(left.ok_or_else(|| mismatch("more argument text than the plan has"))?);
        Ok(())
    }
    /// Refuses a run-time write outside the memory, or one that overlaps bytes read as arguments or
    /// another write: those arguments would not be what was compared.
    fn check_writes(&self, writes: &[(u32, u32)]) -> Result<(), CompileError> {
        let mut spans: Vec<(u64, u64, bool)> = self
            .read
            .borrow()
            .iter()
            .filter(|(_, n)| **n > 0)
            .map(|(p, n)| (u64::from(*p), u64::from(*p) + u64::from(*n), false))
            .collect();
        spans.extend(
            writes
                .iter()
                .map(|(p, n)| (u64::from(*p), u64::from(*p) + u64::from(*n), true)),
        );
        if let Some((start, ..)) = spans.iter().find(|(_, end, w)| *w && *end > self.size) {
            return Err(mismatch(format!("write at {start} is outside the memory")));
        }
        spans.sort_unstable();
        spans.dedup();
        // The furthest end so far, of any span and of the writes.
        let (mut any, mut written) = (0, 0);
        for (start, end, write) in spans {
            if start < written || (write && start < any) {
                return Err(mismatch(format!(
                    "memory at {start} is written at run time and used for something else"
                )));
            }
            any = any.max(end);
            if write {
                written = written.max(end);
            }
        }
        Ok(())
    }
    fn u32(&self, p: u32) -> Result<u32, CompileError> {
        Ok(u32::from_le_bytes(self.bytes(p, 4)?.try_into().unwrap()))
    }
    fn u8(&self, p: u32) -> Result<u8, CompileError> {
        Ok(self.bytes(p, 1)?[0])
    }
    fn string(&self, p: u32, n: u32) -> Result<String, CompileError> {
        self.charge(n as usize)?;
        String::from_utf8(self.bytes(p, n)?.to_vec())
            .map_err(|_| mismatch(format!("string at {p} is not UTF-8")))
    }
    fn word(&self, p: u32, n: u32, slots: &BTreeMap<u32, u32>) -> Result<String, CompileError> {
        self.list(p, n, PART_SIZE)?;
        self.charge(1)?;
        let mut out = String::new();
        for i in 0..n {
            let at = p + PART_SIZE * i;
            let kind = self.u8(at)?;
            let part = match kind {
                0 | 1 => render_part(
                    kind,
                    &self.string(self.u32(at + 4)?, self.u32(at + 8)?)?,
                    self.u8(at + 12)? != 0,
                    None,
                ),
                2 => render_part(
                    2,
                    &self.string(self.u32(at + 4)?, self.u32(at + 8)?)?,
                    false,
                    None,
                ),
                3 => render_part(3, "", self.u8(at + 8)? != 0, slots.get(&(at + 4)).copied()),
                d => return Err(mismatch(format!("part at {at} has discriminant {d}"))),
            };
            self.charge(part.len())?;
            out.push_str(&part);
        }
        Ok(out)
    }
    fn words(
        &self,
        p: u32,
        n: u32,
        slots: &BTreeMap<u32, u32>,
    ) -> Result<Vec<String>, CompileError> {
        self.list(p, n, WORD_SIZE)?;
        (0..n)
            .map(|i| {
                let at = p + WORD_SIZE * i;
                self.word(self.u32(at)?, self.u32(at + 4)?, slots)
            })
            .collect()
    }
}

/// The events of the core module that exports `run`, and that module.
fn derive<'a>(component: &'a [u8], want: &[Ev]) -> Result<(Vec<Ev>, &'a [u8]), CompileError> {
    let mut features = WasmFeatures::default();
    features.insert(WasmFeatures::COMPONENT_MODEL);
    Validator::new_with_features(features)
        .validate_all(component)
        .map_err(|e| mismatch(format!("component does not validate: {e}")))?;

    // Top level: the only import is the host interface; `run` is exported.
    let mut modules = Vec::new();
    let mut imports = Vec::new();
    let mut exports = Vec::new();
    let mut depth = 0u32;
    for payload in Parser::new(0).parse_all(component) {
        let payload = payload.map_err(|e| mismatch(format!("component does not parse: {e}")))?;
        match payload {
            Payload::ComponentStartSection { .. } | Payload::StartSection { .. } => {
                return Err(mismatch("a start function runs before `run`"));
            }
            Payload::ModuleSection {
                unchecked_range, ..
            } => {
                modules
                    .push(&component[unchecked_range.start as usize..unchecked_range.end as usize]);
                depth += 1;
            }
            Payload::ComponentSection { .. } => depth += 1,
            Payload::End(_) if depth > 0 => depth -= 1,
            Payload::ComponentImportSection(r) if depth == 0 => {
                for i in r {
                    let i = i.map_err(|e| mismatch(e.to_string()))?;
                    imports.push(i.name.full_name().into_owned());
                }
            }
            Payload::ComponentExportSection(r) if depth == 0 => {
                for e in r {
                    let e = e.map_err(|e| mismatch(e.to_string()))?;
                    if e.kind == ComponentExternalKind::Func {
                        exports.push(e.name.full_name().into_owned());
                    }
                }
            }
            _ => {}
        }
    }
    if imports != [HOST_INTERFACE] {
        return Err(mismatch(format!(
            "component imports {imports:?}, expected only {HOST_INTERFACE}"
        )));
    }
    if exports != ["run"] {
        return Err(mismatch(format!(
            "component exports functions {exports:?}, expected only run"
        )));
    }

    let mut main = None;
    for m in modules {
        if let Some(found) = read_main(m)? {
            if main.is_some() {
                return Err(mismatch("more than one core module exports `run`"));
            }
            main = Some((found, m));
        }
    }
    let (main, core) = main.ok_or_else(|| mismatch("no core module exports `run`"))?;
    main.memory
        .budget
        .set(2 * want.iter().map(|e| format!("{e:?}").len()).sum::<usize>());
    Ok((walk(&main, want)?, core))
}

/// The only value types the compiler uses. The host's engine cannot load
/// every other one.
fn is_int(t: &ValType) -> bool {
    matches!(t, ValType::I32 | ValType::I64)
}

struct Main<'a> {
    /// Function index → host import name, for imported functions.
    import_names: Vec<String>,
    run_body: wasmparser::FunctionBody<'a>,
    memory: Memory,
}

fn read_main(module: &[u8]) -> Result<Option<Main<'_>>, CompileError> {
    let err = |e: wasmparser::BinaryReaderError| mismatch(e.to_string());
    let mut import_names = Vec::new();
    let mut run_index = None;
    let mut bodies = Vec::new();
    let mut mem = Vec::new();
    let mut size = None;
    let mut segments = 0;
    let mut imports_memory = false;
    let mut exports = Vec::new();
    let mut other = None;
    for payload in Parser::new(0).parse_all(module) {
        match payload.map_err(err)? {
            Payload::ImportSection(r) => {
                for i in r {
                    // The compiler writes one import after the other. The
                    // host's engine does not load a group of them.
                    let Imports::Single(_, i) = i.map_err(err)? else {
                        return Err(mismatch("a group of imports"));
                    };
                    imports_memory |= matches!(i.ty, TypeRef::Memory(_));
                    if let TypeRef::Func(_) = i.ty {
                        import_names.push(if i.module == HOST_INTERFACE {
                            i.name.to_owned()
                        } else {
                            format!("{}#{}", i.module, i.name)
                        });
                    }
                }
            }
            Payload::ExportSection(r) => {
                for e in r {
                    let e = e.map_err(err)?;
                    if e.name == "run" && e.kind == ExternalKind::Func {
                        run_index = Some(e.index);
                    }
                    exports.push((e.name, e.kind));
                }
            }
            Payload::MemorySection(r) => {
                for m in r {
                    let m = m.map_err(err)?;
                    if size.is_some() || m.memory64 || m.shared || m.page_size_log2.is_some() {
                        return Err(mismatch("not one plain 32-bit memory"));
                    }
                    if m.maximum.is_some() {
                        other = Some("a limit on the memory");
                    }
                    size = Some(m.initial.saturating_mul(PAGE));
                }
            }
            Payload::TypeSection(r) => {
                for t in r.into_iter_err_on_gc_types() {
                    let t = t.map_err(err)?;
                    if !t.params().iter().chain(t.results()).all(is_int) {
                        other = Some("a function type the compiler does not write");
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                for l in body.get_locals_reader().map_err(err)? {
                    if !is_int(&l.map_err(err)?.1) {
                        other = Some("a local that is not an integer");
                    }
                }
                bodies.push(body);
            }
            Payload::DataSection(r) => {
                for d in r {
                    let d = d.map_err(err)?;
                    segments += 1;
                    if let DataKind::Active {
                        memory_index,
                        offset_expr,
                    } = d.kind
                    {
                        let mut ops = offset_expr.get_operators_reader();
                        let Operator::I32Const { value } = ops.read().map_err(err)? else {
                            return Err(mismatch("data segment offset is not an i32.const"));
                        };
                        if memory_index != 0 || !matches!(ops.read().map_err(err)?, Operator::End) {
                            return Err(mismatch("data segment offset is not one i32.const"));
                        }
                        if segments != 1 || value as u32 != DATA_BASE {
                            return Err(mismatch(format!(
                                "data segment {segments} at {value}, expected one at {DATA_BASE}"
                            )));
                        }
                        mem.resize(DATA_BASE as usize, 0);
                        mem.extend_from_slice(d.data);
                    } else {
                        other = Some("a passive data segment");
                    }
                }
            }
            Payload::Version { .. }
            | Payload::FunctionSection(_)
            | Payload::CodeSectionStart { .. }
            | Payload::End(_) => {}
            // Written by wit-component. The host's engine reads some others,
            // and may refuse the module because of them.
            Payload::CustomSection(c) if c.name() == "producers" => {}
            _ => other = Some("a section the compiler does not write"),
        }
    }
    // The arguments in the main module's memory are read once, here. Nothing
    // else may fill that memory before `run` starts.
    if imports_memory {
        return Err(mismatch("a core module imports a memory"));
    }
    let Some(run) = run_index else {
        return Ok(None);
    };
    // Such a part can stop the module before `run`, or run after it (an export
    // named `cabi_post_run`). The rebuilt component would have it too.
    if let Some(what) = other {
        return Err(mismatch(format!("the module has {what}")));
    }
    let own = [
        ("memory", ExternalKind::Memory),
        ("run", ExternalKind::Func),
    ];
    if exports != own {
        return Err(mismatch(format!(
            "the module has {} exports, not just `memory` and `run`",
            exports.len()
        )));
    }
    let size = size.ok_or_else(|| mismatch("no memory"))?;
    if size != pages_for((mem.len() as u64).max(DATA_BASE.into())) * PAGE {
        return Err(mismatch("the memory is not the size its data needs"));
    }
    for (i, name) in import_names.iter().enumerate() {
        if !IMPORTS.contains(&name.as_str()) {
            return Err(mismatch(format!(
                "core import {i} is `{name}`, not a host function"
            )));
        }
    }
    let local = (run as usize)
        .checked_sub(import_names.len())
        .ok_or_else(|| mismatch("`run` is an imported function"))?;
    if bodies.len() != 1 || local != 0 {
        return Err(mismatch(format!(
            "expected exactly one defined function, found {}",
            bodies.len()
        )));
    }
    Ok(Some(Main {
        import_names,
        run_body: bodies.remove(0),
        memory: Memory {
            data: mem,
            size,
            read: RefCell::default(),
            budget: Cell::default(),
        },
    }))
}

/// Above any stack the compiler makes: a host call takes 8 values, and an
/// arithmetic expression holds at most two per level.
const MAX_STACK: usize = 4 * ARITH_MAX_DEPTH;

/// How often the text of the plan's events may be computed or searched. An
/// expression is part of a new value at most five times per level around it.
/// Counted instead of timed: the answer is the same on every machine.
const MAX_COMPUTED: usize = 5 * ARITH_MAX_DEPTH;

/// Stops at the first event that is not the plan's (`want`); the caller
/// reports it. Operators that make no event are bounded by the length of the
/// values they compute or search.
fn walk(m: &Main<'_>, want: &[Ev]) -> Result<Vec<Ev>, CompileError> {
    let err = |e: wasmparser::BinaryReaderError| mismatch(e.to_string());
    let mut evs = Vec::new();
    let mut stack: Vec<Val> = Vec::new();
    // Locals that hold a handle or an arithmetic value: set once, traced to
    // the value, and forgotten when the control structure they were set in
    // ends (the code may not have run).
    let mut locals: BTreeMap<u32, Val> = BTreeMap::new();
    // Every other local, by the name its stores go by.
    let mut names: BTreeMap<u32, String> = BTreeMap::new();
    let mut slots: BTreeMap<u32, u32> = BTreeMap::new();
    // Per open control structure, the locals and slots set in it.
    let mut set_in: Vec<(Vec<u32>, Vec<u32>)> = vec![(Vec::new(), Vec::new())];
    // Memory written at run time: capture slots and return areas.
    let mut writes: Vec<(u32, u32)> = Vec::new();
    // Open control structures; true for a scope's block.
    let mut control: Vec<bool> = Vec::new();
    // Operand-stack height where each of them began.
    let mut heights: Vec<usize> = Vec::new();
    // After `br` or `return`, only the control structure's end may follow:
    // code that never runs would otherwise change what is traced here.
    let mut left = false;
    // Arithmetic terms, and per open control structure the value-typed
    // `if` it is: (condition, operand-stack height, the then value).
    let mut syms: Vec<String> = Vec::new();
    let mut vifs: Vec<Option<(String, usize, Option<Val>)>> = Vec::new();
    // The last `arith-get`: its return area and the name it read.
    let mut last_get: Option<(u32, String)> = None;
    // `expand-list`s so far; the return area holds the last one's result.
    let mut lists = 0u32;
    let mut pipes = 0u32;
    // The last `case-match`'s word. All clauses of a `case` share one copy.
    let mut subject: Rc<str> = "".into();
    let (mut calls, mut cases, mut gets) = (0u32, 0u32, 0u32);
    let pop = |stack: &mut Vec<Val>| {
        stack
            .pop()
            .ok_or_else(|| mismatch("operand stack underflow"))
    };
    let konst = |v: Val| match v {
        Val::Const(c) => Ok(c),
        other => Err(mismatch(format!(
            "host argument is {other:?}, not a compile-time constant"
        ))),
    };
    let io = |v: Val| match v {
        Val::Const(0) => Ok(Io::Session),
        Val::Pipe(k) => Ok(Io::Pipe(k)),
        other => Err(mismatch(format!(
            "stdin/stdout is {other:?}, not 0 or a pipe() result"
        ))),
    };
    let mem = &m.memory;

    names.insert(status_local(&m.run_body)?, STATUS.to_owned());

    let mut ops = m.run_body.get_operators_reader().map_err(err)?;
    // No value the plan needs is longer than the event it ends up in.
    let lengths = || want.iter().map(|e| format!("{e:?}").len());
    let longest = lengths().max().unwrap_or_default();
    let mut computed = MAX_COMPUTED * lengths().sum::<usize>();
    let mut compared = 0;
    // Arithmetic terms counted as work so far.
    let mut counted = 0;
    while !ops.eof() {
        // An operator adds at most a few events; each is compared once.
        while let Some(e) = evs.get(compared) {
            if want.get(compared) != Some(e) {
                return Ok(evs);
            }
            compared += 1;
        }
        let length = stack.last().map_or(0, |v| match v {
            Val::Sym(i) => syms[*i as usize].len(),
            Val::Int(t) => t.len(),
            Val::Const(_) | Val::Pipe(_) => 0,
        });
        if length > longest {
            return Err(mismatch("a computed value the plan does not have"));
        }
        for t in &syms[counted..] {
            work(&mut computed, t.len())?;
        }
        counted = syms.len();
        if stack.len() > MAX_STACK {
            return Err(mismatch(
                "more values on the operand stack than any plan needs",
            ));
        }
        let op = ops.read().map_err(err)?;
        if left && !matches!(op, Operator::Else | Operator::End) {
            return Err(mismatch(format!("{op:?} after a branch never runs")));
        }
        left = matches!(op, Operator::Br { .. } | Operator::Return);
        if let Operator::I32Load { memarg }
        | Operator::I32Load8U { memarg }
        | Operator::I64Load { memarg }
        | Operator::I32Store { memarg } = &op
            && memarg.target != wasmparser::MemArgTarget::Memory(0)
        {
            return Err(mismatch("an access to a second memory"));
        }
        if let Operator::Block { blockty } | Operator::Loop { blockty } = &op
            && *blockty != wasmparser::BlockType::Empty
        {
            return Err(mismatch("a block or loop with a value"));
        }
        match op {
            Operator::I32Const { value } => stack.push(Val::Const(value as u32)),
            Operator::LocalGet { local_index } => {
                stack.push(match (locals.get(&local_index), names.get(&local_index)) {
                    (Some(v), _) => v.clone(),
                    (None, Some(n)) => Val::Int(n.clone()),
                    (None, None) => {
                        return Err(mismatch(format!(
                            "local {local_index} is read where it may not be set"
                        )));
                    }
                })
            }
            Operator::LocalSet { local_index } => {
                let v = pop(&mut stack)?;
                if let Val::Pipe(_) | Val::Sym(_) = v {
                    if names.contains_key(&local_index) || locals.insert(local_index, v).is_some() {
                        return Err(mismatch(format!("local {local_index} is set twice")));
                    }
                    if let Some((l, _)) = set_in.last_mut() {
                        l.push(local_index);
                    }
                } else {
                    if locals.contains_key(&local_index) {
                        return Err(mismatch(format!("local {local_index} is set twice")));
                    }
                    let next = names.len() - 1;
                    let name = names
                        .entry(local_index)
                        .or_insert_with(|| format!("l{next}"))
                        .clone();
                    // A value read earlier and still on the stack would be
                    // taken for the new one.
                    let searched = stack.iter().map(|v| match v {
                        Val::Int(t) => t.len(),
                        _ => 0,
                    });
                    work(&mut computed, searched.sum())?;
                    if stack.iter().any(|v| v.reads(&name)) {
                        return Err(mismatch(format!(
                            "local {local_index} changes while its old value is in use"
                        )));
                    }
                    evs.push(Ev::Store(name, v.text(&syms)));
                }
            }
            Operator::I32Eqz => {
                let v = pop(&mut stack)?;
                stack.push(match v {
                    Val::Sym(a) => {
                        let t = format!("(not {})", syms[a as usize]);
                        sym(&mut syms, t)
                    }
                    v => {
                        let t = format!("(eqz32 {})", v.text(&syms));
                        work(&mut computed, t.len())?;
                        Val::Int(t)
                    }
                });
            }
            Operator::I32Load { memarg } => {
                // `expand-list`'s `tuple<u32, u32>`.
                let addr = konst(pop(&mut stack)?)?;
                let part = match memarg.offset {
                    0 => "ptr",
                    4 => "len",
                    _ => "",
                };
                if lists == 0 || addr != RET_AREA || part.is_empty() {
                    return Err(mismatch(format!(
                        "i32.load at {addr}+{} is not an expand-list result",
                        memarg.offset
                    )));
                }
                stack.push(Val::Int(format!("items#{}.{part}", lists - 1)));
            }
            Operator::I64Const { value } => stack.push(sym(&mut syms, value.to_string())),
            Operator::I32Load8U { memarg } => {
                // The discriminant of the last `arith-get`'s `option<s64>`.
                let addr = konst(pop(&mut stack)?)?;
                match &last_get {
                    Some((ret, _))
                        if addr == *ret && memarg.offset == u64::from(ARITH_RET_DISC) =>
                    {
                        stack.push(sym(&mut syms, format!("(some#{})", gets - 1)))
                    }
                    _ => {
                        return Err(mismatch(format!(
                            "i32.load8_u at {addr}+{} is not an arith-get result",
                            memarg.offset
                        )));
                    }
                }
            }
            Operator::I64Load { memarg } => {
                let addr = konst(pop(&mut stack)?)?;
                match &last_get {
                    Some((ret, name))
                        if addr == *ret && memarg.offset == u64::from(ARITH_RET_VALUE) =>
                    {
                        let t = get_term(name, gets - 1);
                        stack.push(sym(&mut syms, t))
                    }
                    _ => {
                        return Err(mismatch(format!(
                            "i64.load at {addr}+{} is not an arith-get result",
                            memarg.offset
                        )));
                    }
                }
            }
            Operator::I64Eqz | Operator::I64ExtendI32U => {
                let a = term(&syms, pop(&mut stack)?)?;
                let f = if matches!(op, Operator::I64Eqz) {
                    "eqz"
                } else {
                    "ext"
                };
                stack.push(sym(&mut syms, format!("({f} {a})")));
            }
            Operator::I64Add
            | Operator::I64Sub
            | Operator::I64Mul
            | Operator::I64DivS
            | Operator::I64RemS
            | Operator::I64Shl
            | Operator::I64ShrS
            | Operator::I64And
            | Operator::I64Or
            | Operator::I64Xor
            | Operator::I64Eq
            | Operator::I64Ne
            | Operator::I64LtS
            | Operator::I64LeS
            | Operator::I64GtS
            | Operator::I64GeS
            | Operator::I64GeU
            | Operator::I32And => {
                let f = match op {
                    Operator::I64Add => "add",
                    Operator::I64Sub => "sub",
                    Operator::I64Mul => "mul",
                    Operator::I64DivS => "div_s",
                    Operator::I64RemS => "rem_s",
                    Operator::I64Shl => "shl",
                    Operator::I64ShrS => "shr_s",
                    Operator::I64And => "and",
                    Operator::I64Or => "or",
                    Operator::I64Xor => "xor",
                    Operator::I64Eq => "eq",
                    Operator::I64Ne => "ne",
                    Operator::I64LtS => "lt_s",
                    Operator::I64LeS => "le_s",
                    Operator::I64GtS => "gt_s",
                    Operator::I64GeS => "ge_s",
                    Operator::I64GeU => "ge_u",
                    _ => "and32",
                };
                let b = term(&syms, pop(&mut stack)?)?;
                let a = term(&syms, pop(&mut stack)?)?;
                let v = format!("({f} {a} {b})");
                if matches!(op, Operator::I64DivS | Operator::I64RemS) {
                    evs.push(Ev::Divide(v.clone()));
                }
                stack.push(sym(&mut syms, v));
            }
            Operator::I32GeU | Operator::I32Sub | Operator::I32Add => {
                let f = match op {
                    // Not the names of the i64 operators: an i32 wraps
                    // where the plan's i64 does not.
                    Operator::I32GeU => "ge_u32",
                    Operator::I32Sub => "sub32",
                    _ => "add32",
                };
                let b = pop(&mut stack)?.text(&syms);
                let a = pop(&mut stack)?.text(&syms);
                let t = format!("({f} {a} {b})");
                work(&mut computed, t.len())?;
                stack.push(Val::Int(t));
            }
            Operator::I32Store { memarg } => {
                let v = pop(&mut stack)?;
                let addr = konst(pop(&mut stack)?)?;
                if memarg.offset != 0 {
                    return Err(mismatch(format!(
                        "store to {addr}+{}, not to a slot",
                        memarg.offset
                    )));
                }
                let Val::Pipe(k) = v else {
                    return Err(mismatch(format!(
                        "store to {addr} of {v:?}, not a pipe handle"
                    )));
                };
                if slots.insert(addr, k).is_some() {
                    return Err(mismatch(format!("slot {addr} is stored twice")));
                }
                writes.push((addr, 4));
                if let Some((_, s)) = set_in.last_mut() {
                    s.push(addr);
                }
                evs.push(Ev::StoreCapture(k));
            }
            Operator::Block { .. } => {
                // A block opened right after scope-push is that scope's block.
                control.push(evs.last() == Some(&Ev::ScopePush));
                vifs.push(None);
                heights.push(stack.len());
                set_in.push(Default::default());
                evs.push(Ev::Block);
            }
            Operator::Loop { .. } => {
                control.push(false);
                vifs.push(None);
                heights.push(stack.len());
                set_in.push(Default::default());
                evs.push(Ev::Loop);
            }
            Operator::If { blockty } => {
                let c = pop(&mut stack)?;
                control.push(false);
                let cond = c.text(&syms);
                match blockty {
                    wasmparser::BlockType::Empty => vifs.push(None),
                    wasmparser::BlockType::Type(_) => {
                        if !matches!(c, Val::Sym(_)) {
                            return Err(mismatch("a value-typed if on a non-arithmetic condition"));
                        }
                        vifs.push(Some((cond.clone(), stack.len(), None)));
                    }
                    wasmparser::BlockType::FuncType(_) => {
                        return Err(mismatch("an if with a function type"));
                    }
                }
                heights.push(stack.len());
                set_in.push(Default::default());
                evs.push(Ev::IfOn(cond));
            }
            Operator::Else => {
                if let Some(Some((_, h, then))) = vifs.last_mut() {
                    let v = pop(&mut stack)?;
                    if stack.len() != *h {
                        return Err(mismatch("a then arm leaves more than one value"));
                    }
                    *then = Some(v);
                }
                if heights.last() != Some(&stack.len()) {
                    return Err(mismatch("a then arm leaves values behind"));
                }
                forget(set_in.last_mut(), &mut locals, &mut slots);
                evs.push(Ev::Else);
            }
            Operator::End => {
                forget(set_in.pop().as_mut(), &mut locals, &mut slots);
                control.pop();
                let value = usize::from(matches!(vifs.last(), Some(Some(_))));
                if heights.pop().is_some_and(|h| stack.len() != h + value) {
                    return Err(mismatch("a control structure leaves values behind"));
                }
                if let Some(Some((c, h, then))) = vifs.pop() {
                    let o = term(&syms, pop(&mut stack)?)?;
                    let t = term(
                        &syms,
                        then.ok_or_else(|| mismatch("a value-typed if with no else"))?,
                    )?;
                    if stack.len() != h {
                        return Err(mismatch("an else arm leaves more than one value"));
                    }
                    stack.push(sym(&mut syms, format!("(if {c} {t} {o})")));
                }
                evs.push(Ev::End);
            }
            Operator::Br { relative_depth } | Operator::BrIf { relative_depth } => {
                let d = relative_depth as usize;
                if d >= control.len() {
                    return Err(mismatch(format!("branch depth {d} leaves the function")));
                }
                let target = control.len() - 1 - d;
                let crossed = control[target + 1..].iter().any(|s| *s);
                if crossed {
                    return Err(mismatch("a branch leaves more than one scope"));
                }
                evs.push(if matches!(op, Operator::BrIf { .. }) {
                    Ev::BrIf(relative_depth, pop(&mut stack)?.text(&syms))
                } else if control[target] {
                    Ev::ExitScope
                } else {
                    Ev::Br(relative_depth)
                });
            }
            Operator::Return => {
                let v = pop(&mut stack)?;
                evs.push(Ev::Return(v.text(&syms)));
            }
            Operator::Call { function_index } => {
                let name = m.import_names.get(function_index as usize).ok_or_else(|| {
                    mismatch(format!("call to non-import function {function_index}"))
                })?;
                match name.as_str() {
                    "pipe" => {
                        stack.push(Val::Pipe(pipes));
                        evs.push(Ev::Pipe(pipes));
                        pipes += 1;
                    }
                    "call" => {
                        let stdout = io(pop(&mut stack)?)?;
                        let stdin = io(pop(&mut stack)?)?;
                        let (rl, rp) = (konst(pop(&mut stack)?)?, konst(pop(&mut stack)?)?);
                        let (sl, sp) = (konst(pop(&mut stack)?)?, konst(pop(&mut stack)?)?);
                        let (al, ap) = (konst(pop(&mut stack)?)?, konst(pop(&mut stack)?)?);
                        let argv = mem.words(ap, al, &slots)?;
                        mem.list(sp, sl, ASSIGN_SIZE)?;
                        mem.list(rp, rl, REDIRECT_SIZE)?;
                        let mut assignments = Vec::new();
                        for i in 0..sl {
                            let at = sp + ASSIGN_SIZE * i;
                            let n = mem.string(mem.u32(at)?, mem.u32(at + 4)?)?;
                            let w = mem.word(mem.u32(at + 8)?, mem.u32(at + 12)?, &slots)?;
                            assignments.push((n, w));
                        }
                        let mut redirects = Vec::new();
                        for i in 0..rl {
                            let at = rp + REDIRECT_SIZE * i;
                            let target = mem.word(mem.u32(at + 8)?, mem.u32(at + 12)?, &slots)?;
                            redirects.push(render_redirect(
                                mem.u32(at)?,
                                mem.u8(at + 4)?,
                                &target,
                                mem.u32(at + 16)?,
                            ));
                        }
                        evs.push(Ev::Call {
                            argv,
                            assignments,
                            redirects,
                            stdin,
                            stdout,
                        });
                        stack.push(Val::Int(format!("call#{calls}")));
                        calls += 1;
                    }
                    "set-var" => {
                        let wl = konst(pop(&mut stack)?)?;
                        let wp = konst(pop(&mut stack)?)?;
                        let nl = konst(pop(&mut stack)?)?;
                        let np = konst(pop(&mut stack)?)?;
                        evs.push(Ev::SetVar(mem.string(np, nl)?, mem.word(wp, wl, &slots)?));
                    }
                    "set-status" => {
                        let v = pop(&mut stack)?;
                        evs.push(Ev::SetStatus(v.text(&syms)));
                    }
                    "expand-list" => {
                        let ret = konst(pop(&mut stack)?)?;
                        if ret != RET_AREA {
                            return Err(mismatch(format!("expand-list returns into {ret}")));
                        }
                        writes.push((ret, RET_AREA_SIZE));
                        lists += 1;
                        let wl = konst(pop(&mut stack)?)?;
                        let wp = konst(pop(&mut stack)?)?;
                        evs.push(Ev::ExpandList(mem.words(wp, wl, &slots)?));
                    }
                    "bind-item" => {
                        let idx = pop(&mut stack)?.text(&syms);
                        let list = pop(&mut stack)?.text(&syms);
                        let vl = konst(pop(&mut stack)?)?;
                        let vp = konst(pop(&mut stack)?)?;
                        evs.push(Ev::BindItem(mem.string(vp, vl)?, list, idx));
                    }
                    "case-match" => {
                        let pl = konst(pop(&mut stack)?)?;
                        let pp = konst(pop(&mut stack)?)?;
                        let sl = konst(pop(&mut stack)?)?;
                        let sp = konst(pop(&mut stack)?)?;
                        let word = mem.word(sp, sl, &slots)?;
                        if *subject != *word {
                            subject = word.into();
                        }
                        let patterns = mem.words(pp, pl, &slots)?;
                        evs.push(Ev::CaseMatch(subject.clone(), patterns));
                        stack.push(Val::Int(format!("case#{cases}")));
                        cases += 1;
                    }
                    "param" => {
                        let wl = konst(pop(&mut stack)?)?;
                        let wp = konst(pop(&mut stack)?)?;
                        let op = konst(pop(&mut stack)?)?;
                        let nl = konst(pop(&mut stack)?)?;
                        let np = konst(pop(&mut stack)?)?;
                        evs.push(Ev::Param(
                            mem.string(np, nl)?,
                            op,
                            mem.word(wp, wl, &slots)?,
                            pipes,
                        ));
                        stack.push(Val::Pipe(pipes));
                        pipes += 1;
                    }
                    "arith-get" => {
                        let ret = konst(pop(&mut stack)?)?;
                        if !ret.is_multiple_of(8) {
                            return Err(mismatch(format!("arith-get returns into {ret}")));
                        }
                        let nl = konst(pop(&mut stack)?)?;
                        let np = konst(pop(&mut stack)?)?;
                        let name = mem.string(np, nl)?;
                        evs.push(Ev::ArithGet(name.clone()));
                        writes.push((ret, ARITH_RET_SIZE));
                        gets += 1;
                        last_get = Some((ret, name));
                    }
                    "arith-set" => {
                        let v = term(&syms, pop(&mut stack)?)?;
                        let nl = konst(pop(&mut stack)?)?;
                        let np = konst(pop(&mut stack)?)?;
                        evs.push(Ev::ArithSet(mem.string(np, nl)?, v));
                    }
                    "arith-fail" => {
                        let fault = konst(pop(&mut stack)?)?;
                        evs.push(Ev::ArithFail(fault));
                    }
                    "arith-text" => {
                        let v = term(&syms, pop(&mut stack)?)?;
                        evs.push(Ev::ArithText(v, pipes));
                        stack.push(Val::Pipe(pipes));
                        pipes += 1;
                    }
                    "scope-push" => evs.push(Ev::ScopePush),
                    "scope-pop" => evs.push(Ev::ScopePop),
                    "site" => {
                        let id = konst(pop(&mut stack)?)?;
                        evs.push(Ev::Site(id));
                    }
                    other => return Err(mismatch(format!("call to unknown import `{other}`"))),
                }
            }
            other => return Err(mismatch(format!("unexpected operator {other:?} in run"))),
        }
    }
    mem.check_writes(&writes)?;
    Ok(evs)
}

/// Forgets the locals and slots set in a control structure that ends.
fn forget(
    set: Option<&mut (Vec<u32>, Vec<u32>)>,
    locals: &mut BTreeMap<u32, Val>,
    slots: &mut BTreeMap<u32, u32>,
) {
    if let Some((l, s)) = set {
        for i in l.drain(..) {
            locals.remove(&i);
        }
        for a in s.drain(..) {
            slots.remove(&a);
        }
    }
}

/// The status local: the local `run` returns, read by its last two
/// operators (`local.get s; end`).
fn status_local(body: &wasmparser::FunctionBody<'_>) -> Result<u32, CompileError> {
    let err = |e: wasmparser::BinaryReaderError| mismatch(e.to_string());
    let mut ops = body.get_operators_reader().map_err(err)?;
    let (mut prev, mut last) = (None, None);
    while !ops.eof() {
        prev = last.replace(ops.read().map_err(err)?);
    }
    match (prev, last) {
        (Some(Operator::LocalGet { local_index }), Some(Operator::End)) => Ok(local_index),
        _ => Err(mismatch(
            "`run` does not end with `local.get <status>; end`",
        )),
    }
}

/// Takes `n` bytes of text to compute or search from what is `left`.
fn work(left: &mut usize, n: usize) -> Result<(), CompileError> {
    *left = left
        .checked_sub(n)
        .ok_or_else(|| mismatch("more work than the plan needs"))?;
    Ok(())
}

/// Records an arithmetic term and returns its value.
fn sym(syms: &mut Vec<String>, t: String) -> Val {
    syms.push(t);
    Val::Sym(syms.len() as u32 - 1)
}

/// The term of an arithmetic value.
fn term(syms: &[String], v: Val) -> Result<String, CompileError> {
    match v {
        Val::Sym(i) => Ok(syms[i as usize].clone()),
        other => Err(mismatch(format!(
            "arithmetic operand is {other:?}, not an arithmetic value"
        ))),
    }
}
