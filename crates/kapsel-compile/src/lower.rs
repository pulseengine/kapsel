//! Lowering: plan nodes to core wasm, one rule per node (see [`crate::RULES`]).
//!
//! Each `select_*` function is the selector for one node category: it returns
//! the rule that lowers the node, or declines with KC-001. The `emit_*`
//! routines are the rules' emission code.

use std::collections::{BTreeMap, BTreeSet};

use kapsel_plan::{
    ARITH_MAX_DEPTH, AndOrOp, Arith, ArithOp, Call, PAndOr, PCaseClause, PIfBranch, PPart,
    PPipeline, PRedirect, PRedirectTarget, PStage, PWord, Plan, RedirectOp, Span,
};
use wasm_encoder::{
    BlockType, CodeSection, ConstExpr, DataSection, EntityType, ExportKind, ExportSection,
    Function, FunctionSection, ImportSection, Instruction, MemArg, MemArgTarget, MemorySection,
    MemoryType, Module, TypeSection, ValType,
};

use crate::layout::*;
use crate::rule::*;
use crate::{CompileError, HOST_INTERFACE, Rule, code};

// Core function indices: the imports in order, then `run`.
pub(crate) const F_PIPE: u32 = 0;
pub(crate) const F_CALL: u32 = 1;
pub(crate) const F_SET_VAR: u32 = 2;
pub(crate) const F_SET_STATUS: u32 = 3;
pub(crate) const F_EXPAND_LIST: u32 = 4;
pub(crate) const F_BIND_ITEM: u32 = 5;
pub(crate) const F_SCOPE_PUSH: u32 = 6;
pub(crate) const F_SCOPE_POP: u32 = 7;
pub(crate) const F_SITE: u32 = 8;
/// The optional imports, each imported only by a plan that uses it, in this
/// order after the fixed ones; `run` follows the imports. Their indices here
/// are placeholders that [`Cx::finish`] maps to the real ones.
pub(crate) const F_CASE_MATCH: u32 = 9;
pub(crate) const F_PARAM: u32 = 10;
pub(crate) const F_ARITH_GET: u32 = 11;
pub(crate) const F_ARITH_SET: u32 = 12;
pub(crate) const F_ARITH_FAIL: u32 = 13;
pub(crate) const F_ARITH_TEXT: u32 = 14;
pub(crate) const IMPORTS: [&str; 15] = [
    "pipe",
    "call",
    "set-var",
    "set-status",
    "expand-list",
    "bind-item",
    "scope-push",
    "scope-pop",
    "site",
    "case-match",
    "param",
    "arith-get",
    "arith-set",
    "arith-fail",
    "arith-text",
];

/// i64 locals are numbered from here while lowering; [`Cx::finish`] maps them
/// to the indices after the i32 locals.
const I64_LOCAL: u32 = 0x4000_0000;

/// wasmparser's limit on locals per function.
const MAX_LOCALS: u32 = 50_000;

/// Target of a `2>&1`-style redirect: the fd lives in `target-fd`.
static EMPTY_WORD: PWord = PWord { parts: Vec::new() };

pub(crate) fn lower(plan: &Plan) -> Result<(Vec<u8>, Vec<&'static str>), CompileError> {
    let mut cx = Cx::default();
    cx.status = cx.new_local();
    cx.emit_list(&plan.body, Handle::Session, Handle::Session, None)?;
    cx.emit(Instruction::LocalGet(cx.status));
    cx.emit(Instruction::End);
    if let Some((construct, why)) = cx.declined.take() {
        return Err(decline(construct, None, why));
    }
    if cx.locals + cx.locals64 > MAX_LOCALS {
        return Err(CompileError::new(
            code::LIMIT,
            "plan",
            None,
            format!(
                "needs {} locals, the limit is {MAX_LOCALS}",
                cx.locals + cx.locals64
            ),
        ));
    }
    if let Some(n) = cx.data.too_long {
        return Err(CompileError::new(
            code::LIMIT,
            "plan",
            None,
            format!("a list of {n} elements exceeds the limit of {MAX_LIST}"),
        ));
    }
    if cx.data.overflow {
        return Err(CompileError::new(
            code::LIMIT,
            "plan",
            None,
            "argument data does not fit a 32-bit memory",
        ));
    }
    let fired = cx.fired.iter().copied().collect();
    Ok((cx.finish(), fired))
}

fn decline(construct: &str, span: Option<Span>, message: impl Into<String>) -> CompileError {
    CompileError::new(code::UNSUPPORTED, construct, span, message)
}

// ---- selectors --------------------------------------------------------------

fn select_link(op: &AndOrOp) -> Rule {
    match op {
        AndOrOp::And => AND_LINK,
        AndOrOp::Or => OR_LINK,
    }
}

fn select_pipeline(p: &PPipeline) -> Result<Rule, CompileError> {
    match p.stages.len() {
        0 => Err(decline("pipeline", None, "pipeline with no stages")),
        1 => Ok(PIPE_SINGLE),
        _ => Ok(PIPE_MULTI),
    }
}

fn select_stage(s: &PStage) -> Result<Rule, CompileError> {
    match s {
        PStage::Call(c) => select_call(c),
        PStage::For { body, .. } | PStage::While { body, .. } if body.is_empty() => {
            Err(decline("loop", None, "loop with an empty body"))
        }
        PStage::For { .. } => Ok(FOR_LOOP),
        PStage::While { condition, .. } if condition.is_empty() => Err(decline(
            "while",
            None,
            "`while`/`until` with an empty condition",
        )),
        PStage::While { until: false, .. } => Ok(WHILE_LOOP),
        PStage::While { until: true, .. } => Ok(UNTIL_LOOP),
        PStage::If { branches, .. }
            if branches.is_empty() || branches.iter().any(|b| b.condition.is_empty()) =>
        {
            Err(decline(
                "if",
                None,
                "`if` with no branch, or a branch with an empty condition",
            ))
        }
        PStage::If {
            branches,
            else_body,
        } if branches.iter().any(|b| b.body.is_empty())
            || else_body.as_ref().is_some_and(Vec::is_empty) =>
        {
            Err(decline(
                "if",
                None,
                "`if` with an empty branch or `else` body",
            ))
        }
        PStage::If { .. } => Ok(IF_CMD),
        PStage::Brace { body } if body.is_empty() => Err(decline(
            "brace-group",
            None,
            "`{ }` group with an empty body",
        )),
        PStage::Brace { .. } => Ok(BRACE_GROUP),
        PStage::Case { clauses, .. }
            if clauses
                .iter()
                .flat_map(|c| &c.patterns)
                .any(|p| p.parts.iter().any(|x| matches!(x, PPart::Capture { .. }))) =>
        {
            Err(decline("case", None, "`case` pattern with a `$(...)`"))
        }
        PStage::Case { clauses, .. } if clauses.iter().any(|c| c.patterns.is_empty()) => {
            Err(decline("case", None, "`case` clause with no pattern"))
        }
        PStage::Case { .. } => Ok(CASE_CMD),
    }
}

fn select_call(c: &Call) -> Result<Rule, CompileError> {
    let span = Some(c.span);
    match &c.tool {
        Some(_) => match c.argv.first() {
            None => Err(decline("call", span, "built-in call with an empty argv")),
            Some(w) if w.as_literal().is_none() => Err(decline(
                "call",
                span,
                "argv[0] is not a literal (dynamic command name)",
            )),
            Some(_) => Ok(CALL_BUILTIN),
        },
        None if !c.argv.is_empty() => Err(decline(
            "call",
            span,
            "command with no tool but with argv words",
        )),
        None if c.assignments.is_empty() => Err(decline(
            "call",
            span,
            "command with no tool and no assignments",
        )),
        None if !c.redirects.is_empty() => Ok(ASSIGN_REDIR),
        None => Ok(ASSIGN_ONLY),
    }
}

fn select_redirect(r: &PRedirect, span: Option<Span>) -> Result<Rule, CompileError> {
    use RedirectOp::*;
    match (&r.op, &r.target) {
        (Read | Write | Append, PRedirectTarget::Word { .. }) => Ok(REDIR_PATH),
        (DupOut | DupIn, PRedirectTarget::Fd { .. }) => Ok(REDIR_DUP),
        (Heredoc, PRedirectTarget::Heredoc { .. }) => Ok(HEREDOC),
        (op, t) => Err(decline(
            "redirect",
            span,
            format!(
                "operator {op:?} with a {} target",
                match t {
                    PRedirectTarget::Word { .. } => "word",
                    PRedirectTarget::Fd { .. } => "fd",
                    PRedirectTarget::Heredoc { .. } => "heredoc",
                }
            ),
        )),
    }
}

/// KD-12: an expression deeper than [`ARITH_MAX_DEPTH`], or an operator in a
/// position it cannot take (a binary operator as unary, `&&=`, ...). The
/// parser produces neither; a hand-written plan can. Iterative, so a deep
/// tree is measured without recursing.
pub(crate) fn arith_shape(e: &Arith) -> Result<(), String> {
    use ArithOp as O;
    let mut stack = vec![(e, 1usize)];
    while let Some((e, d)) = stack.pop() {
        if d > ARITH_MAX_DEPTH {
            return Err(format!(
                "`$(( ))` expression deeper than {ARITH_MAX_DEPTH} levels"
            ));
        }
        let bad =
            |op: ArithOp, place: &str| Err(format!("`$(( ))` with {op:?} as a {place} operator"));
        match e {
            Arith::Num { .. } | Arith::Var { .. } => {}
            Arith::Unary { op, arg } => {
                if !matches!(op, O::Neg | O::Plus | O::Not | O::BitNot) {
                    return bad(*op, "unary");
                }
                stack.push((arg, d + 1));
            }
            Arith::Binary { op, lhs, rhs } => {
                if matches!(op, O::Neg | O::Plus | O::Not | O::BitNot) {
                    return bad(*op, "binary");
                }
                stack.push((lhs, d + 1));
                stack.push((rhs, d + 1));
            }
            Arith::Cond { cond, then, other } => {
                stack.push((cond, d + 1));
                stack.push((then, d + 1));
                stack.push((other, d + 1));
            }
            Arith::Assign { op, value, .. } => {
                if let Some(op) = op
                    && !matches!(
                        op,
                        O::Mul
                            | O::Div
                            | O::Rem
                            | O::Add
                            | O::Sub
                            | O::Shl
                            | O::Shr
                            | O::BitAnd
                            | O::BitXor
                            | O::BitOr
                    )
                {
                    return bad(*op, "compound-assignment");
                }
                stack.push((value, d + 1));
            }
        }
    }
    Ok(())
}

fn select_part(p: &PPart) -> Rule {
    match p {
        PPart::Lit { .. } => PART_LIT,
        PPart::Var { .. } => PART_VAR,
        PPart::Glob { .. } => PART_GLOB,
        PPart::Capture { .. } => CAPTURE,
        PPart::Param { .. } => PARAM_OP,
        PPart::Arith { .. } => ARITH,
    }
}

// ---- emission ---------------------------------------------------------------

/// A pipe handle known at compile time (`0`, the session stream) or held in
/// a local.
#[derive(Clone, Copy)]
enum Handle {
    Session,
    Local(u32),
}

/// Compile-time data segment, addressed from [`DATA_BASE`].
#[derive(Default)]
struct Data {
    bytes: Vec<u8>,
    strings: BTreeMap<String, u32>,
    overflow: bool,
    /// The longest list over [`MAX_LIST`] elements, if any.
    too_long: Option<usize>,
}

impl Data {
    /// A list of `n` elements of `stride` bytes, 4-aligned. Lists longer than
    /// [`MAX_LIST`] are declined (KC-003); below it `stride * n` cannot wrap.
    fn alloc_list(&mut self, n: usize, stride: u32) -> u32 {
        if n > MAX_LIST as usize {
            self.too_long = Some(self.too_long.unwrap_or(0).max(n));
            self.overflow = true;
            return 0;
        }
        self.alloc(stride * n as u32, 4)
    }

    fn alloc(&mut self, size: u32, align: u32) -> u32 {
        let start = align_up(self.bytes.len() as u64, align as u64);
        let end = start + size as u64;
        if DATA_BASE as u64 + end > MAX_END {
            self.overflow = true;
            return 0;
        }
        self.bytes.resize(end as usize, 0);
        DATA_BASE + start as u32
    }

    fn put_u32(&mut self, addr: u32, v: u32) {
        if self.overflow {
            return;
        }
        let o = (addr - DATA_BASE) as usize;
        self.bytes[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put_u8(&mut self, addr: u32, v: u8) {
        if self.overflow {
            return;
        }
        self.bytes[(addr - DATA_BASE) as usize] = v;
    }

    /// Returns `(ptr, len)`; identical strings share one copy.
    fn string(&mut self, s: &str) -> (u32, u32) {
        if let Some(&p) = self.strings.get(s) {
            return (p, s.len() as u32);
        }
        let p = self.alloc(s.len() as u32, 1);
        if self.overflow {
            return (0, 0);
        }
        let o = (p - DATA_BASE) as usize;
        self.bytes[o..o + s.len()].copy_from_slice(s.as_bytes());
        self.strings.insert(s.to_owned(), p);
        (p, s.len() as u32)
    }
}

/// Work that must run before a call, in word order: a `$(...)` body whose
/// output handle is stored into `slot` (KC-R12), or a parameter operator
/// whose result handle is (KC-R27), or an arithmetic expansion
/// whose result handle is (KC-R28).
enum Capture<'a> {
    Body {
        slot: u32,
        body: &'a [PAndOr],
    },
    Param {
        slot: u32,
        name: (u32, u32),
        op: u32,
        word: (u32, u32),
    },
    Arith {
        slot: u32,
        expr: &'a Arith,
    },
}

impl Capture<'_> {
    fn is_body(&self) -> bool {
        matches!(self, Capture::Body { .. })
    }
    fn runs_a_command(&self) -> bool {
        matches!(self, Capture::Body { body, .. } if !body.is_empty())
    }
}

#[derive(Default)]
struct Cx {
    data: Data,
    code: Vec<Instruction<'static>>,
    locals: u32,
    status: u32,
    fired: BTreeSet<&'static str>,
    /// Open control structures (block, loop, if) at the current point.
    depth: u32,
    /// `depth` just inside each open scope's block, innermost last.
    scopes: Vec<u32>,
    /// The next command's `site` id: commands are numbered in the pre-order
    /// walk of `kapsel_plan::Plan::commands`.
    next_site: u32,
    /// A `case` was lowered: the module imports `case-match`.
    uses_case: bool,
    /// A parameter operator was lowered: the module imports `param`.
    uses_param: bool,
    /// i64 locals, numbered from [`I64_LOCAL`].
    locals64: u32,
    /// Which arithmetic host functions the lowered `$(( ))` parts call.
    uses_arith_get: bool,
    uses_arith_set: bool,
    uses_arith_fail: bool,
    uses_arith_text: bool,
    /// The `option<s64>` return area of `arith-get`, allocated once.
    arith_ret: Option<u32>,
    /// The first word part that is declined (KD-12, KD-13), and why.
    declined: Option<(&'static str, String)>,
}

impl Cx {
    fn fire(&mut self, r: Rule) {
        self.fired.insert(r.id);
    }

    fn emit(&mut self, i: Instruction<'static>) {
        match i {
            Instruction::Block(_) | Instruction::Loop(_) | Instruction::If(_) => self.depth += 1,
            Instruction::End => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
        self.code.push(i);
    }

    fn new_local(&mut self) -> u32 {
        self.locals += 1;
        self.locals - 1
    }

    fn handle(&mut self, h: Handle) {
        match h {
            Handle::Session => self.emit(Instruction::I32Const(0)),
            Handle::Local(l) => self.emit(Instruction::LocalGet(l)),
        }
    }

    fn i32(&mut self, v: u32) {
        self.emit(Instruction::I32Const(v as i32));
    }

    // ---- data layout -------------------------------------------------------

    /// Lays out a word; `$(...)` parts are pushed onto `caps` in order.
    fn word<'a>(&mut self, w: &'a PWord, caps: &mut Vec<Capture<'a>>) -> (u32, u32) {
        let n = w.parts.len();
        let base = self.data.alloc_list(n, PART_SIZE);
        let n = n as u32;
        for (i, p) in w.parts.iter().enumerate() {
            let at = base + PART_SIZE * i as u32;
            let rule = select_part(p);
            self.fire(rule);
            match p {
                PPart::Lit { text, quoted } | PPart::Var { name: text, quoted } => {
                    let disc = if rule == PART_LIT { 0 } else { 1 };
                    let (sp, sl) = self.data.string(text);
                    self.data.put_u8(at + PART_DISC, disc);
                    self.data.put_u32(at + PART_STR_PTR, sp);
                    self.data.put_u32(at + PART_STR_LEN, sl);
                    self.data.put_u8(at + PART_QUOTED, *quoted as u8);
                }
                PPart::Glob { pattern } => {
                    let (sp, sl) = self.data.string(pattern);
                    self.data.put_u8(at + PART_DISC, 2);
                    self.data.put_u32(at + PART_STR_PTR, sp);
                    self.data.put_u32(at + PART_STR_LEN, sl);
                }
                PPart::Capture { body, quoted } => {
                    self.data.put_u8(at + PART_DISC, 3);
                    self.data.put_u8(at + PART_CAP_QUOTED, *quoted as u8);
                    caps.push(Capture::Body {
                        slot: at + PART_CAP_PIPE,
                        body,
                    });
                }
                PPart::Param {
                    name,
                    op,
                    word,
                    quoted,
                } => {
                    // The result arrives as a pipe, passed as a `captured`
                    // part. An expansion in the operator's word (the parser
                    // refuses it) is declined (KD-13), so laying the word out
                    // pushes nothing onto `caps`.
                    if word.parts.iter().any(|p| {
                        !matches!(
                            p,
                            PPart::Lit { .. } | PPart::Var { .. } | PPart::Glob { .. }
                        )
                    }) {
                        let why = "an expansion in the word of `${name<op>word}`";
                        self.declined.get_or_insert(("param-op", why.into()));
                        continue;
                    }
                    self.uses_param = true;
                    self.data.put_u8(at + PART_DISC, 3);
                    self.data.put_u8(at + PART_CAP_QUOTED, *quoted as u8);
                    let name = self.data.string(name);
                    let word = self.word(word, caps);
                    caps.push(Capture::Param {
                        slot: at + PART_CAP_PIPE,
                        name,
                        op: param_op_index(*op),
                        word,
                    });
                }
                PPart::Arith { expr, quoted } => {
                    // The decimal result arrives as a pipe, passed as a
                    // `captured` part. A tree the parser would not produce
                    // is declined before anything walks it (KD-12).
                    self.data.put_u8(at + PART_DISC, 3);
                    self.data.put_u8(at + PART_CAP_QUOTED, *quoted as u8);
                    match arith_shape(expr) {
                        Ok(()) => caps.push(Capture::Arith {
                            slot: at + PART_CAP_PIPE,
                            expr,
                        }),
                        Err(why) => {
                            self.declined.get_or_insert(("arithmetic", why));
                        }
                    }
                }
            }
        }
        (base, n)
    }

    fn word_list<'a>(&mut self, ws: &'a [PWord], caps: &mut Vec<Capture<'a>>) -> (u32, u32) {
        let n = ws.len();
        let base = self.data.alloc_list(n, WORD_SIZE);
        let n = n as u32;
        for (i, w) in ws.iter().enumerate() {
            let (p, l) = self.word(w, caps);
            let at = base + WORD_SIZE * i as u32;
            self.data.put_u32(at + LIST_PTR, p);
            self.data.put_u32(at + LIST_LEN, l);
        }
        (base, n)
    }

    fn redirects<'a>(
        &mut self,
        rs: &'a [PRedirect],
        span: Option<Span>,
        caps: &mut Vec<Capture<'a>>,
    ) -> Result<(u32, u32), CompileError> {
        let n = rs.len();
        let base = self.data.alloc_list(n, REDIRECT_SIZE);
        let n = n as u32;
        for (i, r) in rs.iter().enumerate() {
            let rule = select_redirect(r, span)?;
            self.fire(rule);
            let at = base + REDIRECT_SIZE * i as u32;
            let ((wp, wl), target_fd) = match &r.target {
                PRedirectTarget::Word { word } => (self.word(word, caps), 0),
                PRedirectTarget::Heredoc { body } => (self.word(body, caps), 0),
                PRedirectTarget::Fd { fd } => (self.word(&EMPTY_WORD, caps), *fd),
            };
            self.data.put_u32(at + REDIR_FD, r.fd);
            self.data.put_u8(at + REDIR_OP, redirect_op_index(&r.op));
            self.data.put_u32(at + REDIR_TARGET_PTR, wp);
            self.data.put_u32(at + REDIR_TARGET_LEN, wl);
            self.data.put_u32(at + REDIR_TARGET_FD, target_fd);
        }
        Ok((base, n))
    }

    fn assignments<'a>(
        &mut self,
        asg: &'a [(String, PWord)],
        caps: &mut Vec<Capture<'a>>,
    ) -> (u32, u32) {
        let n = asg.len();
        let base = self.data.alloc_list(n, ASSIGN_SIZE);
        let n = n as u32;
        for (i, (name, w)) in asg.iter().enumerate() {
            let at = base + ASSIGN_SIZE * i as u32;
            let (np, nl) = self.data.string(name);
            let (wp, wl) = self.word(w, caps);
            self.data.put_u32(at + ASSIGN_NAME_PTR, np);
            self.data.put_u32(at + ASSIGN_NAME_LEN, nl);
            self.data.put_u32(at + ASSIGN_WORD_PTR, wp);
            self.data.put_u32(at + ASSIGN_WORD_LEN, wl);
        }
        (base, n)
    }

    // ---- control flow ------------------------------------------------------

    /// KC-R01. `;`-separated and-or lists. Leaves the last status in `status`.
    fn emit_list(
        &mut self,
        list: &[PAndOr],
        stdin: Handle,
        stdout: Handle,
        span: Option<Span>,
    ) -> Result<(), CompileError> {
        self.fire(LIST_SEQ);
        for ao in list {
            self.emit_pipeline(&ao.first, stdin, stdout, span)?;
            for (op, p) in &ao.rest {
                // KC-R02 / KC-R03
                let rule = select_link(op);
                self.fire(rule);
                self.emit(Instruction::LocalGet(self.status));
                if rule == AND_LINK {
                    self.emit(Instruction::I32Eqz);
                }
                self.emit(Instruction::If(BlockType::Empty));
                self.emit_pipeline(p, stdin, stdout, span)?;
                self.emit(Instruction::End);
            }
        }
        Ok(())
    }

    /// KC-R04 / KC-R05, then KC-R06 when negated.
    fn emit_pipeline(
        &mut self,
        p: &PPipeline,
        stdin: Handle,
        stdout: Handle,
        span: Option<Span>,
    ) -> Result<(), CompileError> {
        let rule = select_pipeline(p)?;
        self.fire(rule);
        let n = p.stages.len();
        let mut pipes = Vec::with_capacity(n - 1);
        for _ in 1..n {
            let l = self.new_local();
            self.emit(Instruction::Call(F_PIPE));
            self.emit(Instruction::LocalSet(l));
            pipes.push(Handle::Local(l));
        }
        for (i, stage) in p.stages.iter().enumerate() {
            let sin = if i == 0 { stdin } else { pipes[i - 1] };
            let sout = if i + 1 == n { stdout } else { pipes[i] };
            if n >= 2 {
                // KC-R19: each stage of a multi-stage pipeline is a subshell.
                self.fire(SCOPE_STAGE);
                self.emit_scoped(|cx| cx.emit_stage(stage, sin, sout, span))?;
            } else {
                self.emit_stage(stage, sin, sout, span)?;
            }
        }
        if p.negated {
            self.fire(PIPE_NEGATE);
            self.emit(Instruction::LocalGet(self.status));
            self.emit(Instruction::I32Eqz);
            self.emit(Instruction::LocalSet(self.status));
        }
        self.emit(Instruction::LocalGet(self.status));
        self.emit(Instruction::Call(F_SET_STATUS));
        Ok(())
    }

    fn emit_stage(
        &mut self,
        s: &PStage,
        stdin: Handle,
        stdout: Handle,
        span: Option<Span>,
    ) -> Result<(), CompileError> {
        let rule = select_stage(s)?;
        self.fire(rule);
        // Every command node takes a site id, in pre-order (before its captures).
        let site = match s {
            PStage::Call(_) => {
                self.next_site += 1;
                self.next_site - 1
            }
            _ => 0,
        };
        match s {
            PStage::Call(c) if rule == CALL_BUILTIN => self.emit_call(c, site, stdin, stdout),
            PStage::Call(c) if rule == ASSIGN_REDIR => {
                self.emit_assign_redirect(c, site, stdin, stdout)
            }
            PStage::Call(c) => self.emit_assign_only(c, stdin),
            PStage::For { var, items, body } => {
                self.emit_for(var, items, body, stdin, stdout, span)
            }
            PStage::While {
                until,
                condition,
                body,
            } => self.emit_while(*until, condition, body, stdin, stdout, span),
            PStage::If {
                branches,
                else_body,
            } => self.emit_if(branches, else_body.as_deref(), stdin, stdout, span),
            // KC-R25: the body in the current scope; its last status stands.
            PStage::Brace { body } => self.emit_list(body, stdin, stdout, span),
            PStage::Case { word, clauses } => self.emit_case(word, clauses, stdin, stdout, span),
        }
    }

    /// KC-R12. Runs each capture body into a fresh pipe and stores the handle
    /// into the capture's slot. Leaves the last body's status in `status`.
    fn emit_captures(
        &mut self,
        caps: &[Capture<'_>],
        stdin: Handle,
        span: Option<Span>,
    ) -> Result<(), CompileError> {
        for c in caps {
            match c {
                Capture::Body { slot, body } => {
                    let pipe = self.new_local();
                    self.emit(Instruction::Call(F_PIPE));
                    self.emit(Instruction::LocalSet(pipe));
                    self.emit_scoped(|cx| cx.emit_list(body, stdin, Handle::Local(pipe), span))?;
                    self.i32(*slot);
                    self.emit(Instruction::LocalGet(pipe));
                    self.emit(Instruction::I32Store(mem(0)));
                }
                Capture::Param {
                    slot,
                    name,
                    op,
                    word,
                } => self.emit_param(*slot, *name, *op, *word),
                Capture::Arith { slot, expr } => self.emit_arith(*slot, expr),
            }
        }
        Ok(())
    }

    /// KC-R27. `param` computes the operator's result into a pipe whose
    /// handle goes into the part's slot. A 0 handle means `:?` / `?` reported
    /// its error: status 2 ends the innermost scope (KC-R20), or the plan
    /// (KC-R21), as `exit 2` would. The status is otherwise unchanged.
    fn emit_param(&mut self, slot: u32, name: (u32, u32), op: u32, word: (u32, u32)) {
        self.fire(PARAM_OP);
        let h = self.new_local();
        self.i32(name.0);
        self.i32(name.1);
        self.i32(op);
        self.i32(word.0);
        self.i32(word.1);
        self.emit(Instruction::Call(F_PARAM));
        self.emit(Instruction::LocalSet(h));
        self.emit(Instruction::LocalGet(h));
        self.emit(Instruction::I32Eqz);
        self.emit(Instruction::If(BlockType::Empty));
        self.i32(2);
        self.emit_exit_with_top();
        self.emit(Instruction::End);
        self.i32(slot);
        self.emit(Instruction::LocalGet(h));
        self.emit(Instruction::I32Store(mem(0)));
    }

    /// KC-R28. Evaluates a `$(( ))` expression on the i64 operand stack and
    /// stores `arith-text`'s handle into the part's slot. Every error (a
    /// variable that is not a number, division by zero, a division that
    /// overflows, a shift count outside 0..=63) ends the innermost scope, or
    /// the plan, with status 2, as `exit 2` would; `&&`, `||` and `?:`
    /// evaluate only the operand that decides. The status is otherwise
    /// unchanged.
    fn emit_arith(&mut self, slot: u32, e: &Arith) {
        self.fire(ARITH);
        self.arith_expr(e);
        self.uses_arith_text = true;
        self.emit(Instruction::Call(F_ARITH_TEXT));
        let h = self.new_local();
        self.emit(Instruction::LocalSet(h));
        self.i32(slot);
        self.emit(Instruction::LocalGet(h));
        self.emit(Instruction::I32Store(mem(0)));
    }

    /// An i64 local; [`Cx::finish`] maps it after the i32 locals.
    fn new_local64(&mut self) -> u32 {
        self.locals64 += 1;
        I64_LOCAL + self.locals64 - 1
    }

    /// `arith-fail(fault)`, then the exit path with status 2.
    fn arith_fail(&mut self, fault: u32) {
        self.uses_arith_fail = true;
        self.i32(fault);
        self.emit(Instruction::Call(F_ARITH_FAIL));
        self.i32(2);
        self.emit_exit_with_top();
    }

    /// Pushes `$name`'s value; a value that is not a number (`none`, which
    /// the host has reported) exits with status 2.
    fn arith_get(&mut self, name: &str) {
        self.uses_arith_get = true;
        let ret = match self.arith_ret {
            Some(r) => r,
            None => {
                let r = self.data.alloc(ARITH_RET_SIZE, ARITH_RET_ALIGN);
                self.arith_ret = Some(r);
                r
            }
        };
        let (np, nl) = self.data.string(name);
        self.i32(np);
        self.i32(nl);
        self.i32(ret);
        self.emit(Instruction::Call(F_ARITH_GET));
        self.i32(ret);
        self.emit(Instruction::I32Load8U(mem8(ARITH_RET_DISC as u64)));
        self.emit(Instruction::I32Eqz);
        self.emit(Instruction::If(BlockType::Empty));
        self.i32(2);
        self.emit_exit_with_top();
        self.emit(Instruction::End);
        self.i32(ret);
        self.emit(Instruction::I64Load(mem64(ARITH_RET_VALUE as u64)));
    }

    /// Pushes the value of `e`. Recursion is bounded by [`ARITH_MAX_DEPTH`]
    /// (`arith_shape` declines deeper trees before this runs).
    fn arith_expr(&mut self, e: &Arith) {
        use Instruction as I;
        let i64r = BlockType::Result(ValType::I64);
        match e {
            Arith::Num { value } => self.emit(I::I64Const(*value)),
            Arith::Var { name } => self.arith_get(name),
            Arith::Unary { op, arg } => {
                if *op == ArithOp::Neg {
                    self.emit(I::I64Const(0));
                }
                self.arith_expr(arg);
                match op {
                    ArithOp::Neg => self.emit(I::I64Sub),
                    ArithOp::Not => {
                        self.emit(I::I64Eqz);
                        self.emit(I::I64ExtendI32U);
                    }
                    ArithOp::BitNot => {
                        self.emit(I::I64Const(-1));
                        self.emit(I::I64Xor);
                    }
                    // `+a`; `arith_shape` allows no other unary operator.
                    _ => {}
                }
            }
            Arith::Binary {
                op: op @ (ArithOp::And | ArithOp::Or),
                lhs,
                rhs,
            } => {
                // `a && b`: 0 when a is 0, else (b != 0); `a || b`: 1 when
                // a is not 0, else (b != 0). b runs only in the else arm.
                self.arith_expr(lhs);
                self.emit(I::I64Eqz);
                if *op == ArithOp::Or {
                    self.emit(I::I32Eqz);
                }
                self.emit(I::If(i64r));
                self.emit(I::I64Const(if *op == ArithOp::And { 0 } else { 1 }));
                self.emit(I::Else);
                self.arith_expr(rhs);
                self.emit(I::I64Const(0));
                self.emit(I::I64Ne);
                self.emit(I::I64ExtendI32U);
                self.emit(I::End);
            }
            Arith::Binary { op, lhs, rhs } => {
                self.arith_expr(lhs);
                self.arith_expr(rhs);
                self.arith_binop(*op);
            }
            Arith::Cond { cond, then, other } => {
                self.arith_expr(cond);
                self.emit(I::I64Const(0));
                self.emit(I::I64Ne);
                self.emit(I::If(i64r));
                self.arith_expr(then);
                self.emit(I::Else);
                self.arith_expr(other);
                self.emit(I::End);
            }
            Arith::Assign { name, op, value } => {
                match op {
                    Some(op) => {
                        // As dash: the value first, then the name is read.
                        self.arith_expr(value);
                        let v = self.new_local64();
                        self.emit(I::LocalSet(v));
                        self.arith_get(name);
                        self.emit(I::LocalGet(v));
                        self.arith_binop(*op);
                    }
                    None => self.arith_expr(value),
                }
                self.uses_arith_set = true;
                let t = self.new_local64();
                let (np, nl) = self.data.string(name);
                self.emit(I::LocalSet(t));
                self.i32(np);
                self.i32(nl);
                self.emit(I::LocalGet(t));
                self.emit(I::Call(F_ARITH_SET));
                self.emit(I::LocalGet(t));
            }
        }
    }

    /// A binary operator on the two i64 values on the stack (lhs below).
    /// `/` and `%` check for a zero divisor and for INT64_MIN by -1; `<<`
    /// and `>>` check that the count is in 0..=63 (an unsigned compare, so a
    /// negative count fails too).
    fn arith_binop(&mut self, op: ArithOp) {
        use Instruction as I;
        let cmp = |cx: &mut Self, i: Instruction<'static>| {
            cx.emit(i);
            cx.emit(I::I64ExtendI32U);
        };
        match op {
            ArithOp::Add => self.emit(I::I64Add),
            ArithOp::Sub => self.emit(I::I64Sub),
            ArithOp::Mul => self.emit(I::I64Mul),
            ArithOp::Div | ArithOp::Rem => {
                let (l, r) = (self.new_local64(), self.new_local64());
                self.emit(I::LocalSet(r));
                self.emit(I::LocalSet(l));
                self.emit(I::LocalGet(r));
                self.emit(I::I64Eqz);
                self.emit(I::If(BlockType::Empty));
                self.arith_fail(ARITH_FAULT_DIV_ZERO);
                self.emit(I::End);
                self.emit(I::LocalGet(l));
                self.emit(I::I64Const(i64::MIN));
                self.emit(I::I64Eq);
                self.emit(I::LocalGet(r));
                self.emit(I::I64Const(-1));
                self.emit(I::I64Eq);
                self.emit(I::I32And);
                self.emit(I::If(BlockType::Empty));
                self.arith_fail(ARITH_FAULT_DIV_OVERFLOW);
                self.emit(I::End);
                self.emit(I::LocalGet(l));
                self.emit(I::LocalGet(r));
                self.emit(if op == ArithOp::Div {
                    I::I64DivS
                } else {
                    I::I64RemS
                });
            }
            ArithOp::Shl | ArithOp::Shr => {
                let (l, r) = (self.new_local64(), self.new_local64());
                self.emit(I::LocalSet(r));
                self.emit(I::LocalSet(l));
                self.emit(I::LocalGet(r));
                self.emit(I::I64Const(64));
                self.emit(I::I64GeU);
                self.emit(I::If(BlockType::Empty));
                self.arith_fail(ARITH_FAULT_SHIFT);
                self.emit(I::End);
                self.emit(I::LocalGet(l));
                self.emit(I::LocalGet(r));
                self.emit(if op == ArithOp::Shl {
                    I::I64Shl
                } else {
                    I::I64ShrS
                });
            }
            ArithOp::Lt => cmp(self, I::I64LtS),
            ArithOp::Le => cmp(self, I::I64LeS),
            ArithOp::Gt => cmp(self, I::I64GtS),
            ArithOp::Ge => cmp(self, I::I64GeS),
            ArithOp::Eq => cmp(self, I::I64Eq),
            ArithOp::Ne => cmp(self, I::I64Ne),
            ArithOp::BitAnd => self.emit(I::I64And),
            ArithOp::BitXor => self.emit(I::I64Xor),
            ArithOp::BitOr => self.emit(I::I64Or),
            // Unary operators and the lazy `&&` / `||` never reach here:
            // `arith_shape` declines them as binary or compound-assignment
            // operators, and `arith_expr` lowers `&&` / `||` itself.
            ArithOp::Neg
            | ArithOp::Plus
            | ArithOp::Not
            | ArithOp::BitNot
            | ArithOp::And
            | ArithOp::Or => unreachable!("arith_shape declines {op:?} here"),
        }
    }

    /// The exit path for a status on the value stack: it becomes `status`
    /// and ends the innermost scope (KC-R20), or `run` returns it when no
    /// scope is open (KC-R21).
    fn emit_exit_with_top(&mut self) {
        match self.scopes.last().copied() {
            Some(scope_depth) => {
                self.fire(EXIT_SCOPE);
                self.emit(Instruction::LocalSet(self.status));
                self.emit(Instruction::Br(self.depth - scope_depth));
            }
            None => {
                self.fire(EXIT_PLAN);
                self.emit(Instruction::Return);
            }
        }
    }

    /// KC-R08. `X=1 Y=$(...)`: status 0, or the last capture's status (POSIX).
    fn emit_assign_only(&mut self, c: &Call, stdin: Handle) -> Result<(), CompileError> {
        let mut caps = Vec::new();
        let mut sets = Vec::with_capacity(c.assignments.len());
        for (name, w) in &c.assignments {
            let (np, nl) = self.data.string(name);
            let (wp, wl) = self.word(w, &mut caps);
            sets.push((np, nl, wp, wl));
        }
        self.i32(0);
        self.emit(Instruction::LocalSet(self.status));
        self.emit_captures(&caps, stdin, Some(c.span))?;
        for (np, nl, wp, wl) in sets {
            self.i32(np);
            self.i32(nl);
            self.i32(wp);
            self.i32(wl);
            self.emit(Instruction::Call(F_SET_VAR));
        }
        Ok(())
    }

    /// KC-R07. Captures, the call, then the `exit` check: 256 + n ends the
    /// innermost scope with status n (KC-R20), or stops the plan with status
    /// n when no scope is open (KC-R21).
    fn emit_call(
        &mut self,
        c: &Call,
        site: u32,
        stdin: Handle,
        stdout: Handle,
    ) -> Result<(), CompileError> {
        let span = Some(c.span);
        let mut caps = Vec::new();
        // POSIX expansion order: command words, redirections, assignments.
        let (ap, al) = self.word_list(&c.argv, &mut caps);
        let (rp, rl) = self.redirects(&c.redirects, span, &mut caps)?;
        let (sp, sl) = self.assignments(&c.assignments, &mut caps);
        self.emit_captures(&caps, stdin, span)?;
        self.emit_site_call(site, (ap, al), (sp, sl), (rp, rl), stdin, stdout);
        Ok(())
    }

    /// KC-R23. `X=1 > f`: assignments and redirects but no command name
    /// (POSIX 2.9.1). The assignments persist in the current environment
    /// (`set-var` each, in order); then a call of `:` (argv `[":"]`, no
    /// assignments) performs the redirects. The status is that call's when a
    /// redirect fails (non-zero, with the variables still set), else the last
    /// command substitution's, else 0 (POSIX 2.9.1: `X=$(false) > f` is 1).
    /// Expansion order as for a call: redirections, then assignments.
    fn emit_assign_redirect(
        &mut self,
        c: &Call,
        site: u32,
        stdin: Handle,
        stdout: Handle,
    ) -> Result<(), CompileError> {
        let span = Some(c.span);
        let colon = [PWord::literal(":")];
        let mut caps = Vec::new();
        let (ap, al) = self.word_list(&colon, &mut caps);
        let (rp, rl) = self.redirects(&c.redirects, span, &mut caps)?;
        let mut sets = Vec::with_capacity(c.assignments.len());
        for (name, w) in &c.assignments {
            let (np, nl) = self.data.string(name);
            let (wp, wl) = self.word(w, &mut caps);
            sets.push((np, nl, wp, wl));
        }
        let (sp, sl) = self.assignments(&[], &mut caps);
        self.emit_captures(&caps, stdin, span)?;
        // The last capture's status, kept across the call. An empty `$()`
        // runs nothing and has no status.
        let captured = caps.iter().any(Capture::runs_a_command).then(|| {
            let l = self.new_local();
            self.emit(Instruction::LocalGet(self.status));
            self.emit(Instruction::LocalSet(l));
            l
        });
        for (np, nl, wp, wl) in sets {
            self.i32(np);
            self.i32(nl);
            self.i32(wp);
            self.i32(wl);
            self.emit(Instruction::Call(F_SET_VAR));
        }
        self.emit_site_call(site, (ap, al), (sp, sl), (rp, rl), stdin, stdout);
        // POSIX 2.9.1: with no command name the status is the last command
        // substitution's; a failed redirect (a non-zero call) still wins.
        if let Some(l) = captured {
            self.emit(Instruction::LocalGet(self.status));
            self.emit(Instruction::I32Eqz);
            self.emit(Instruction::If(BlockType::Empty));
            self.emit(Instruction::LocalGet(l));
            self.emit(Instruction::LocalSet(self.status));
            self.emit(Instruction::End);
        }
        Ok(())
    }

    /// `site(id)`, the host call, then the `exit` check: 256 + n ends the
    /// innermost scope with status n (KC-R20), or stops the plan with status
    /// n when no scope is open (KC-R21).
    fn emit_site_call(
        &mut self,
        site: u32,
        (ap, al): (u32, u32),
        (sp, sl): (u32, u32),
        (rp, rl): (u32, u32),
        stdin: Handle,
        stdout: Handle,
    ) {
        // The command's site, right before its call (after its captures, which
        // name their own sites).
        self.fire(CALL_SITE);
        self.i32(site);
        self.emit(Instruction::Call(F_SITE));
        self.i32(ap);
        self.i32(al);
        self.i32(sp);
        self.i32(sl);
        self.i32(rp);
        self.i32(rl);
        self.handle(stdin);
        self.handle(stdout);
        self.emit(Instruction::Call(F_CALL));
        self.emit(Instruction::LocalSet(self.status));
        self.emit(Instruction::LocalGet(self.status));
        self.i32(256);
        self.emit(Instruction::I32GeU);
        self.emit(Instruction::If(BlockType::Empty));
        self.emit(Instruction::LocalGet(self.status));
        self.i32(256);
        self.emit(Instruction::I32Sub);
        match self.scopes.last().copied() {
            Some(scope_depth) => {
                self.fire(EXIT_SCOPE);
                self.emit(Instruction::LocalSet(self.status));
                // Branch to the end of the scope's block; scope-pop follows it.
                self.emit(Instruction::Br(self.depth - scope_depth));
            }
            None => {
                self.fire(EXIT_PLAN);
                self.emit(Instruction::Return);
            }
        }
        self.emit(Instruction::End);
    }

    /// Runs `body` in a subshell scope: `scope-push`, a block that an `exit`
    /// inside branches out of, `scope-pop`. The status after the pop is the
    /// body's status, or n after `exit n`.
    fn emit_scoped(
        &mut self,
        body: impl FnOnce(&mut Self) -> Result<(), CompileError>,
    ) -> Result<(), CompileError> {
        self.emit(Instruction::Call(F_SCOPE_PUSH));
        self.emit(Instruction::Block(BlockType::Empty));
        self.scopes.push(self.depth);
        body(self)?;
        self.scopes.pop();
        self.emit(Instruction::End);
        self.emit(Instruction::Call(F_SCOPE_POP));
        Ok(())
    }

    /// KC-R09. `expand-list`, then bind and run the body per item. Status is
    /// the last body's, 0 when the list is empty.
    fn emit_for(
        &mut self,
        var: &str,
        items: &[PWord],
        body: &[PAndOr],
        stdin: Handle,
        stdout: Handle,
        span: Option<Span>,
    ) -> Result<(), CompileError> {
        let mut caps = Vec::new();
        let (wp, wl) = self.word_list(items, &mut caps);
        self.emit_captures(&caps, stdin, span)?;
        let (vp, vl) = self.data.string(var);
        let list = self.new_local();
        let count = self.new_local();
        let idx = self.new_local();
        let last = self.new_local();
        self.i32(wp);
        self.i32(wl);
        self.i32(RET_AREA);
        self.emit(Instruction::Call(F_EXPAND_LIST));
        self.i32(RET_AREA);
        self.emit(Instruction::I32Load(mem(0)));
        self.emit(Instruction::LocalSet(list));
        self.i32(RET_AREA);
        self.emit(Instruction::I32Load(mem(4)));
        self.emit(Instruction::LocalSet(count));
        self.i32(0);
        self.emit(Instruction::LocalSet(idx));
        self.i32(0);
        self.emit(Instruction::LocalSet(last));
        self.emit(Instruction::Block(BlockType::Empty));
        self.emit(Instruction::Loop(BlockType::Empty));
        self.emit(Instruction::LocalGet(idx));
        self.emit(Instruction::LocalGet(count));
        self.emit(Instruction::I32GeU);
        self.emit(Instruction::BrIf(1));
        self.i32(vp);
        self.i32(vl);
        self.emit(Instruction::LocalGet(list));
        self.emit(Instruction::LocalGet(idx));
        self.emit(Instruction::Call(F_BIND_ITEM));
        self.emit_list(body, stdin, stdout, span)?;
        self.emit(Instruction::LocalGet(self.status));
        self.emit(Instruction::LocalSet(last));
        self.emit(Instruction::LocalGet(idx));
        self.i32(1);
        self.emit(Instruction::I32Add);
        self.emit(Instruction::LocalSet(idx));
        self.emit(Instruction::Br(0));
        self.emit(Instruction::End);
        self.emit(Instruction::End);
        self.emit(Instruction::LocalGet(last));
        self.emit(Instruction::LocalSet(self.status));
        Ok(())
    }

    /// KC-R10 / KC-R11. Status is the last body's, 0 when it never ran.
    fn emit_while(
        &mut self,
        until: bool,
        condition: &[PAndOr],
        body: &[PAndOr],
        stdin: Handle,
        stdout: Handle,
        span: Option<Span>,
    ) -> Result<(), CompileError> {
        let last = self.new_local();
        self.i32(0);
        self.emit(Instruction::LocalSet(last));
        self.emit(Instruction::Block(BlockType::Empty));
        self.emit(Instruction::Loop(BlockType::Empty));
        self.emit_list(condition, stdin, stdout, span)?;
        self.emit(Instruction::LocalGet(self.status));
        if until {
            // until: leave when the condition succeeds
            self.emit(Instruction::I32Eqz);
        }
        self.emit(Instruction::BrIf(1));
        self.emit_list(body, stdin, stdout, span)?;
        self.emit(Instruction::LocalGet(self.status));
        self.emit(Instruction::LocalSet(last));
        self.emit(Instruction::Br(0));
        self.emit(Instruction::End);
        self.emit(Instruction::End);
        self.emit(Instruction::LocalGet(last));
        self.emit(Instruction::LocalSet(self.status));
        Ok(())
    }

    /// KC-R24. Each branch nests in the previous one's `else`: run the
    /// condition, and on status 0 the body; otherwise the next branch, then
    /// the `else` body. With no branch taken and no `else`, the status is 0.
    fn emit_if(
        &mut self,
        branches: &[PIfBranch],
        else_body: Option<&[PAndOr]>,
        stdin: Handle,
        stdout: Handle,
        span: Option<Span>,
    ) -> Result<(), CompileError> {
        for b in branches {
            self.emit_list(&b.condition, stdin, stdout, span)?;
            self.emit(Instruction::LocalGet(self.status));
            self.emit(Instruction::I32Eqz);
            self.emit(Instruction::If(BlockType::Empty));
            self.emit_list(&b.body, stdin, stdout, span)?;
            self.emit(Instruction::Else);
        }
        if let Some(e) = else_body {
            self.emit_list(e, stdin, stdout, span)?;
        } else {
            self.i32(0);
            self.emit(Instruction::LocalSet(self.status));
        }
        for _ in branches {
            self.emit(Instruction::End);
        }
        Ok(())
    }

    /// KC-R26. The word's `$(...)` bodies run once (KC-R12); then each
    /// clause calls `case-match` with the word and its patterns, and the
    /// first that matches runs its body. With no match, or an empty body,
    /// the status is 0.
    fn emit_case(
        &mut self,
        word: &PWord,
        clauses: &[PCaseClause],
        stdin: Handle,
        stdout: Handle,
        span: Option<Span>,
    ) -> Result<(), CompileError> {
        self.uses_case = true;
        let mut caps = Vec::new();
        let (sp, sl) = self.word(word, &mut caps);
        self.emit_captures(&caps, stdin, span)?;
        for c in clauses {
            self.case_clause(sp, sl, c, stdin, stdout, span)?;
        }
        self.i32(0);
        self.emit(Instruction::LocalSet(self.status));
        for _ in clauses {
            self.emit(Instruction::End);
        }
        Ok(())
    }

    /// One clause: its test and body, up to the `else` the next one goes in.
    fn case_clause(
        &mut self,
        sp: u32,
        sl: u32,
        clause: &PCaseClause,
        stdin: Handle,
        stdout: Handle,
        span: Option<Span>,
    ) -> Result<(), CompileError> {
        let mut caps = Vec::new();
        let (pp, pl) = self.word_list(&clause.patterns, &mut caps);
        if caps.iter().any(Capture::is_body) {
            return Err(decline("case", span, "`case` pattern with a `$(...)`"));
        }
        // Parameter operators in this clause's patterns run right before its
        // test, as POSIX expands each pattern only when it is tried.
        self.emit_captures(&caps, stdin, span)?;
        self.i32(sp);
        self.i32(sl);
        self.i32(pp);
        self.i32(pl);
        self.emit(Instruction::Call(F_CASE_MATCH));
        self.emit(Instruction::If(BlockType::Empty));
        if clause.body.is_empty() {
            self.i32(0);
            self.emit(Instruction::LocalSet(self.status));
        } else {
            self.emit_list(&clause.body, stdin, stdout, span)?;
        }
        self.emit(Instruction::Else);
        Ok(())
    }

    // ---- module assembly ---------------------------------------------------

    fn finish(self) -> Vec<u8> {
        let i32s = |n: usize| vec![ValType::I32; n];
        let mut types = TypeSection::new();
        types.ty().function([], [ValType::I32]); // 0: pipe, run
        types.ty().function(i32s(8), [ValType::I32]); // 1: call
        types.ty().function(i32s(4), []); // 2: set-var, bind-item
        types.ty().function(i32s(1), []); // 3: set-status, site
        types.ty().function(i32s(3), []); // 4: expand-list (retptr)
        types.ty().function([], []); // 5: scope-push, scope-pop

        let mut imports = ImportSection::new();
        for (name, ty) in IMPORTS.iter().zip([0, 1, 2, 3, 4, 2, 5, 5, 3]) {
            imports.import(HOST_INTERFACE, name, EntityType::Function(ty));
        }
        // The optional imports in use, in IMPORTS order, each with its own
        // type; a placeholder index maps to its place among them. A plan that
        // uses none of them gives the same module as before they existed.
        use ValType::{I32, I64};
        let optional: [(bool, u32, Vec<ValType>, Vec<ValType>); 6] = [
            (self.uses_case, F_CASE_MATCH, i32s(4), vec![I32]),
            (self.uses_param, F_PARAM, i32s(5), vec![I32]),
            (self.uses_arith_get, F_ARITH_GET, i32s(3), vec![]),
            (
                self.uses_arith_set,
                F_ARITH_SET,
                vec![I32, I32, I64],
                vec![],
            ),
            (self.uses_arith_fail, F_ARITH_FAIL, i32s(1), vec![]),
            (self.uses_arith_text, F_ARITH_TEXT, vec![I64], vec![I32]),
        ];
        let mut next_ty = 6;
        let mut next_fn = 9;
        let mut remap = BTreeMap::new();
        for (used, placeholder, params, results) in optional {
            if !used {
                continue;
            }
            types.ty().function(params, results);
            imports.import(
                HOST_INTERFACE,
                IMPORTS[placeholder as usize],
                EntityType::Function(next_ty),
            );
            remap.insert(placeholder, next_fn);
            next_ty += 1;
            next_fn += 1;
        }
        let f_run = next_fn;

        let mut funcs = FunctionSection::new();
        funcs.function(0);

        let total = DATA_BASE as u64 + self.data.bytes.len() as u64;
        let mut memory = MemorySection::new();
        memory.memory(MemoryType {
            minimum: pages_for(total),
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        });

        let mut exports = ExportSection::new();
        exports.export("memory", ExportKind::Memory, 0);
        exports.export("run", ExportKind::Func, f_run);

        let mut code = CodeSection::new();
        // A plan without `$(( ))` declares no i64 locals, so its module is
        // the same as before arithmetic existed.
        let mut groups = vec![(self.locals, ValType::I32)];
        if self.locals64 > 0 {
            groups.push((self.locals64, ValType::I64));
        }
        let mut f = Function::new(groups);
        let local = |l: u32| {
            if l >= I64_LOCAL {
                self.locals + (l - I64_LOCAL)
            } else {
                l
            }
        };
        for i in &self.code {
            match i {
                Instruction::Call(p) if *p >= F_CASE_MATCH => {
                    f.instruction(&Instruction::Call(remap[p]));
                }
                Instruction::LocalGet(l) => {
                    f.instruction(&Instruction::LocalGet(local(*l)));
                }
                Instruction::LocalSet(l) => {
                    f.instruction(&Instruction::LocalSet(local(*l)));
                }
                Instruction::LocalTee(l) => {
                    f.instruction(&Instruction::LocalTee(local(*l)));
                }
                _ => {
                    f.instruction(i);
                }
            }
        }
        code.function(&f);

        let mut data = DataSection::new();
        data.active(
            0,
            &ConstExpr::i32_const(DATA_BASE as i32),
            self.data.bytes.iter().copied(),
        );

        let mut m = Module::new();
        m.section(&types);
        m.section(&imports);
        m.section(&funcs);
        m.section(&memory);
        m.section(&exports);
        m.section(&code);
        m.section(&data);
        m.finish()
    }
}

pub(crate) fn redirect_op_index(op: &RedirectOp) -> u8 {
    match op {
        RedirectOp::Read => 0,
        RedirectOp::Write => 1,
        RedirectOp::Append => 2,
        RedirectOp::DupOut => 3,
        RedirectOp::DupIn => 4,
        RedirectOp::Heredoc => 5,
    }
}

fn mem(offset: u64) -> MemArg {
    MemArg {
        offset,
        align: 2,
        target: MemArgTarget::Memory(0),
        ordering: None,
    }
}

fn mem8(offset: u64) -> MemArg {
    MemArg {
        align: 0,
        ..mem(offset)
    }
}

fn mem64(offset: u64) -> MemArg {
    MemArg {
        align: 3,
        ..mem(offset)
    }
}

/// The canonical ABI discriminant of WIT `param-op`: its declaration order.
pub(crate) fn param_op_index(op: kapsel_plan::ParamOp) -> u32 {
    use kapsel_plan::ParamOp as P;
    match op {
        P::Default => 0,
        P::DefaultUnset => 1,
        P::Assign => 2,
        P::AssignUnset => 3,
        P::Error => 4,
        P::ErrorUnset => 5,
        P::Alt => 6,
        P::AltUnset => 7,
        P::Length => 8,
        P::TrimSuffix => 9,
        P::TrimSuffixLong => 10,
        P::TrimPrefix => 11,
        P::TrimPrefixLong => 12,
    }
}
