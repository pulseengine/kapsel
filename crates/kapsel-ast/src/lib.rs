//! Typed syntax tree for kapsel's POSIX subset (REQ-KS-010).
//!
//! This is the contract between the parser (`kapsel-syntax`) and the check
//! stage (`kapsel-check`). The parser keeps a lossless rowan tree internally
//! (DD-KS-002) and lowers it to these types. Every node carries the byte span
//! of its source, so a refusal can quote exactly what it refuses.
//!
//! The subset: pipes, redirection, `&&` and `||`, `;` and newlines, quoting,
//! parameters, globs, heredocs, `$(...)`, `for`/`while`/`until` loops,
//! `if`/`elif`/`else`, `{ }` groups and `case`.
//! Anything else is a [`ParseError`] naming the construct; it never reaches
//! execution.

use serde::{Deserialize, Serialize};

/// Byte range `[start, end)` in the source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }
}

/// A whole script or `-c` command: and-or lists separated by `;` or newlines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Script {
    pub items: Vec<AndOrList>,
    pub span: Span,
}

/// `p1 && p2 || p3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndOrList {
    pub first: Pipeline,
    pub rest: Vec<(AndOrOp, Pipeline)>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AndOrOp {
    And,
    Or,
}

/// A POSIX parameter operator (2.6.2). The `_unset` forms are the ones
/// written without `:`, which test only whether the parameter is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ParamOp {
    /// `${x:-w}`
    Default,
    /// `${x-w}`
    DefaultUnset,
    /// `${x:=w}`
    Assign,
    /// `${x=w}`
    AssignUnset,
    /// `${x:?w}`
    Error,
    /// `${x?w}`
    ErrorUnset,
    /// `${x:+w}`
    Alt,
    /// `${x+w}`
    AltUnset,
    /// `${#x}`
    Length,
    /// `${x%p}`
    TrimSuffix,
    /// `${x%%p}`
    TrimSuffixLong,
    /// `${x#p}`
    TrimPrefix,
    /// `${x##p}`
    TrimPrefixLong,
}

impl ParamOp {
    /// The operator as written after the name (`:-`, `%%`, ...); `#` for
    /// the length form, which is written before the name.
    pub fn text(self) -> &'static str {
        match self {
            Self::Default => ":-",
            Self::DefaultUnset => "-",
            Self::Assign => ":=",
            Self::AssignUnset => "=",
            Self::Error => ":?",
            Self::ErrorUnset => "?",
            Self::Alt => ":+",
            Self::AltUnset => "+",
            Self::Length => "#",
            Self::TrimSuffix => "%",
            Self::TrimSuffixLong => "%%",
            Self::TrimPrefix => "#",
            Self::TrimPrefixLong => "##",
        }
    }

    /// The word is a pattern (`%`, `%%`, `#`, `##`).
    pub fn is_trim(self) -> bool {
        matches!(
            self,
            Self::TrimSuffix | Self::TrimSuffixLong | Self::TrimPrefix | Self::TrimPrefixLong
        )
    }

    /// The operator that follows a name, by its text.
    pub fn after_name(s: &str) -> Option<Self> {
        Some(match s {
            ":-" => Self::Default,
            "-" => Self::DefaultUnset,
            ":=" => Self::Assign,
            "=" => Self::AssignUnset,
            ":?" => Self::Error,
            "?" => Self::ErrorUnset,
            ":+" => Self::Alt,
            "+" => Self::AltUnset,
            "%" => Self::TrimSuffix,
            "%%" => Self::TrimSuffixLong,
            "#" => Self::TrimPrefix,
            "##" => Self::TrimPrefixLong,
            _ => return None,
        })
    }
}

/// The deepest `$(( ))` expression tree kapsel accepts. The parser refuses
/// deeper ones and the compiler declines them (KD-12), so nothing that walks
/// an expression recurses further than this.
pub const ARITH_MAX_DEPTH: usize = 64;

/// A `$(( ))` expression (POSIX 2.6.4), evaluated in signed 64-bit
/// two's-complement arithmetic as dash does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Arith {
    /// A constant (decimal, octal or hex in the source).
    Num { value: i64 },
    /// A variable read as an integer: unset or empty is 0.
    Var { name: String },
    /// `-a`, `+a`, `!a`, `~a`.
    Unary { op: ArithOp, arg: Box<Arith> },
    /// `a op b`; `&&` and `||` evaluate `rhs` only when it decides.
    Binary {
        op: ArithOp,
        lhs: Box<Arith>,
        rhs: Box<Arith>,
    },
    /// `c ? a : b`: only the chosen branch is evaluated.
    Cond {
        cond: Box<Arith>,
        then: Box<Arith>,
        other: Box<Arith>,
    },
    /// `name = v` or `name op= v`; the value is the result.
    Assign {
        name: String,
        op: Option<ArithOp>,
        value: Box<Arith>,
    },
}

/// The operators of `$(( ))`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ArithOp {
    Neg,
    Plus,
    Not,
    BitNot,
    Mul,
    Div,
    Rem,
    Add,
    Sub,
    Shl,
    Shr,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    BitAnd,
    BitXor,
    BitOr,
    And,
    Or,
}

impl Arith {
    /// The depth of the tree, computed without recursion.
    pub fn depth(&self) -> usize {
        let mut max = 0;
        let mut stack = vec![(self, 1usize)];
        while let Some((e, d)) = stack.pop() {
            max = max.max(d);
            match e {
                Arith::Num { .. } | Arith::Var { .. } => {}
                Arith::Unary { arg, .. } => stack.push((arg, d + 1)),
                Arith::Assign { value, .. } => stack.push((value, d + 1)),
                Arith::Binary { lhs, rhs, .. } => {
                    stack.push((lhs, d + 1));
                    stack.push((rhs, d + 1));
                }
                Arith::Cond { cond, then, other } => {
                    stack.push((cond, d + 1));
                    stack.push((then, d + 1));
                    stack.push((other, d + 1));
                }
            }
        }
        max
    }
}

/// `[!] c1 | c2 | ...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pipeline {
    pub negated: bool,
    pub commands: Vec<Command>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Command {
    Simple(SimpleCommand),
    For(ForLoop),
    /// `while` and `until`.
    While(WhileLoop),
    /// `if ... then ... [elif ... then ...] [else ...] fi`.
    If(IfCmd),
    /// `{ list; }`: the list in the current shell; its status is the last
    /// command's.
    Brace(BraceGroup),
    /// `case word in pattern|pattern) list ;; ... esac`.
    Case(CaseCmd),
}

/// `NAME=value ... word ... redirect ...`. `words` may be empty when the
/// command is only assignments (`X=1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimpleCommand {
    pub assignments: Vec<Assignment>,
    pub words: Vec<Word>,
    pub redirects: Vec<Redirect>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assignment {
    pub name: String,
    pub value: Word,
    pub span: Span,
}

/// One shell word, as a sequence of parts that are concatenated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Word {
    pub parts: Vec<WordPart>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum WordPart {
    /// Unquoted text, backslash escapes already removed.
    Literal { text: String },
    /// `'...'`.
    SingleQuoted { text: String },
    /// `"..."`; contains only `Literal`, `Param`, `ParamOp`, `CommandSubst` and
    /// `Arith`.
    DoubleQuoted { parts: Vec<WordPart> },
    /// `$name`, `${name}`, and the specials `$?`, `$#`, `$0`..`$9`, `$@`, `$*`.
    Param { name: String },
    /// `${name<op>word}` and `${#name}` (POSIX 2.6.2). `word` holds only
    /// unquoted literal text, plain parameters and, for the trim operators,
    /// globs; the parser refuses anything else inside it.
    ParamOp {
        name: String,
        op: ParamOp,
        word: Vec<WordPart>,
    },
    /// `$(...)`. Backquotes are refused.
    CommandSubst { script: Box<Script> },
    /// `$(( ))` (POSIX 2.6.4).
    Arith { expr: Arith },
    /// Unquoted `*`, `?` or `[...]`.
    Glob { glob: GlobPart },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum GlobPart {
    Star,
    Question,
    /// Bracket expression contents, without the brackets.
    Class {
        set: String,
    },
}

/// `[fd]op target`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Redirect {
    /// Explicit fd before the operator, if any (`2>`).
    pub fd: Option<u32>,
    pub op: RedirectOp,
    pub target: RedirectTarget,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RedirectOp {
    /// `<`
    Read,
    /// `>`
    Write,
    /// `>>`
    Append,
    /// `>&`
    DupOut,
    /// `<&`
    DupIn,
    /// `<<` and `<<-`
    Heredoc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum RedirectTarget {
    Word {
        word: Word,
    },
    /// `2>&1`: the duplicated fd.
    Fd {
        fd: u32,
    },
    /// Heredoc body. `quoted` is true when the delimiter was quoted, in which
    /// case `body` is a single literal part with no expansion.
    Heredoc {
        body: Word,
        quoted: bool,
        strip_tabs: bool,
    },
}

/// `for var in items; do body; done`. Without `in`, the parser refuses
/// (positional parameters are not in the subset yet).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForLoop {
    pub var: String,
    pub items: Vec<Word>,
    pub body: Vec<AndOrList>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhileLoop {
    /// `until` when true.
    pub until: bool,
    pub condition: Vec<AndOrList>,
    pub body: Vec<AndOrList>,
    pub span: Span,
}

/// `if c1; then b1; elif c2; then b2; else b3; fi`: `branches` holds each
/// condition with its body, in order (the `if` branch first); `else_body` is
/// `None` without `else`. With no branch taken and no `else`, the status is 0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IfCmd {
    pub branches: Vec<IfBranch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub else_body: Option<Vec<AndOrList>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IfBranch {
    pub condition: Vec<AndOrList>,
    pub body: Vec<AndOrList>,
}

impl IfCmd {
    /// Every condition and body, in source order, then the else body.
    pub fn lists(&self) -> Vec<&[AndOrList]> {
        let mut v: Vec<&[AndOrList]> = Vec::new();
        for b in &self.branches {
            v.push(&b.condition);
            v.push(&b.body);
        }
        if let Some(e) = &self.else_body {
            v.push(e);
        }
        v
    }
}

/// `{ list; }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BraceGroup {
    pub body: Vec<AndOrList>,
    pub span: Span,
}

/// `case word in ... esac`: the first clause with a pattern that matches the
/// expanded word runs its body. With no match, or an empty body, the status
/// is 0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseCmd {
    pub word: Word,
    pub clauses: Vec<CaseClause>,
    pub span: Span,
}

/// `pattern|pattern) list ;;`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseClause {
    pub patterns: Vec<Word>,
    pub body: Vec<AndOrList>,
    pub span: Span,
}

/// A construct outside the subset, or malformed input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseError {
    /// Stable short name of the construct, e.g. `"subshell"`, `"backquote"`,
    /// `"function-definition"`, `"param-operator"`,
    /// `"background"`, or `"syntax"` for malformed input.
    pub construct: String,
    pub message: String,
    pub span: Span,
    /// What the parser expected at this point, for "expected X, found Y".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected: Vec<String>,
    /// A concrete fix, e.g. "use \$(...) instead of backquotes".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
}
