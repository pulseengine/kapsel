//! The check stage's output (REQ-KS-011, REQ-KS-013) and kapsel's exit codes
//! (REQ-KS-014).
//!
//! A [`Plan`] is the only thing the compiler accepts (REQ-KS-022): there is no
//! path from source text to a compiled module that does not go through
//! `kapsel_check::check`. The plan serializes as versioned JSON
//! (`schema: "kapsel.plan.v0"`) for `kapsel check --json` and
//! `zwinger explain`.

use serde::{Deserialize, Serialize};

pub use kapsel_ast::{ARITH_MAX_DEPTH, AndOrOp, Arith, ArithOp, ParamOp, RedirectOp, Span};

pub mod sem;
pub mod zwinger;

pub const PLAN_SCHEMA: &str = "kapsel.plan.v0";

/// What `kapsel check` produces: a plan, or a refusal. Never both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum CheckOutcome {
    Plan(Plan),
    Refused(Refusal),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Refusal {
    pub schema: String,
    pub source_sha256: String,
    /// At least one finding has `severity: refuse`.
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Plan {
    pub schema: String,
    /// Hex sha256 of the exact source text the plan was made from.
    pub source_sha256: String,
    pub body: Vec<PAndOr>,
    /// What the plan needs, as far as static analysis can tell.
    pub grants: Grants,
    /// Findings with `severity: warn`. Refuse findings never appear in a plan.
    pub warnings: Vec<Finding>,
}

/// A rule hit. Rule ids are stable, e.g. `KS-R001` (`|| true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Finding {
    pub rule: String,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    /// The exact source text of `span`.
    pub excerpt: String,
    /// A concrete fix the user can apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// Extra context lines (why the rule exists, what was measured).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Secondary spans with labels, e.g. the earlier command a duplicate repeats.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<Related>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Related {
    pub span: Span,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Refuse,
    Warn,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Grants {
    /// Paths read, as written in the source (literal paths only).
    pub read: Vec<String>,
    /// Paths written or created, as written in the source (literal only).
    pub write: Vec<String>,
    /// True when some path depends on a parameter or command substitution, so
    /// the lists above are incomplete and the host must decide at run time.
    pub dynamic: bool,
    /// Native programs needed. Always empty in v0.3 (native tools are refused).
    pub native: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PAndOr {
    pub first: PPipeline,
    pub rest: Vec<(AndOrOp, PPipeline)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PPipeline {
    pub negated: bool,
    pub stages: Vec<PStage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PStage {
    Call(Call),
    For {
        var: String,
        items: Vec<PWord>,
        body: Vec<PAndOr>,
    },
    While {
        until: bool,
        condition: Vec<PAndOr>,
        body: Vec<PAndOr>,
    },
    /// `if`/`elif`/`else`: the first branch whose condition exits 0 runs its
    /// body; otherwise `else_body`, if any. With no branch taken and no
    /// `else`, the status is 0.
    If {
        branches: Vec<PIfBranch>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        else_body: Option<Vec<PAndOr>>,
    },
    /// `{ list; }`: the list in the current shell; its status is the last
    /// command's.
    Brace {
        body: Vec<PAndOr>,
    },
    /// `case word in pattern|pattern) list ;; ... esac`: the word is expanded
    /// once, without field splitting or pathname expansion; the first clause
    /// with a matching pattern runs its body. With no match, or an empty
    /// body, the status is 0.
    Case {
        word: PWord,
        clauses: Vec<PCaseClause>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PCaseClause {
    pub patterns: Vec<PWord>,
    pub body: Vec<PAndOr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PIfBranch {
    pub condition: Vec<PAndOr>,
    pub body: Vec<PAndOr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Call {
    /// `None` for an assignment-only command (`X=1`): the compiler emits
    /// `set-var` for each assignment and no call.
    pub tool: Option<Tool>,
    /// Includes the command name as `argv[0]`, which is always a literal.
    pub argv: Vec<PWord>,
    pub assignments: Vec<(String, PWord)>,
    pub redirects: Vec<PRedirect>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case", tag = "kind", content = "name")]
pub enum Tool {
    /// A command implemented by kapsel (REQ-KS-025), including the special
    /// built-ins `cd`, `export`, `exit`, `true`, `false`, `:`, `test`, `[`.
    Builtin(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PRedirect {
    /// Resolved fd: the explicit one, or 0 for `<`/`<&`/heredoc, 1 otherwise.
    pub fd: u32,
    pub op: RedirectOp,
    pub target: PRedirectTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PRedirectTarget {
    Word {
        word: PWord,
    },
    Fd {
        fd: u32,
    },
    /// Heredoc body; a quoted delimiter gives a single quoted literal.
    Heredoc {
        body: PWord,
    },
}

/// A word after the check stage: quoting is resolved into per-part flags,
/// which is what expansion needs (field splitting and globbing apply only to
/// unquoted parts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PWord {
    pub parts: Vec<PPart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PPart {
    Lit {
        text: String,
        quoted: bool,
    },
    Var {
        name: String,
        quoted: bool,
    },
    /// Glob pattern text in fnmatch syntax (`*`, `?`, `[...]`), always unquoted.
    Glob {
        pattern: String,
    },
    /// `$(...)`: run `body` with stdout captured, then substitute the output
    /// with trailing newlines removed.
    Capture {
        body: Vec<PAndOr>,
        quoted: bool,
    },
    /// `${name<op>word}` or `${#name}` (POSIX 2.6.2): the host computes the
    /// value, and the result is then split like any unquoted expansion when
    /// `quoted` is false. `word` holds `Lit`, `Var` and, for the trim
    /// operators, `Glob` parts; in a trim pattern every part is unquoted, so
    /// a variable's value is pattern text, as in a `case` pattern.
    Param {
        name: String,
        op: ParamOp,
        word: PWord,
        quoted: bool,
    },
    /// `$(( ))` (POSIX 2.6.4): the compiled component evaluates `expr` in
    /// signed 64-bit arithmetic and substitutes the decimal result.
    Arith {
        expr: Arith,
        quoted: bool,
    },
}

impl PWord {
    pub fn literal(text: impl Into<String>) -> Self {
        Self {
            parts: vec![PPart::Lit {
                text: text.into(),
                quoted: false,
            }],
        }
    }

    /// The word's text if it has no expansions at all.
    pub fn as_literal(&self) -> Option<String> {
        let mut out = String::new();
        for p in &self.parts {
            match p {
                PPart::Lit { text, .. } => out.push_str(text),
                _ => return None,
            }
        }
        Some(out)
    }

    /// Whether pathname expansion may turn this word into other text, as the
    /// host's `expand_fields` decides: a glob part, an unquoted expansion
    /// (its value may hold pattern characters), or unquoted literal text that
    /// forms a pattern with the rest of the word (`[a""-c]`, `[a"-"c]`).
    /// Quoted text is literal; a quoted expansion is one literal stretch.
    /// `$?`, `$#` and `$(( ))` expand to a number, which never globs.
    pub fn may_glob(&self) -> bool {
        let mut chars: Vec<(char, bool)> = Vec::new();
        for p in &self.parts {
            match p {
                PPart::Lit { text, quoted } => {
                    chars.extend(text.chars().map(|c| (c, !*quoted && c != '\\')))
                }
                PPart::Glob { pattern } => chars.extend(pattern.chars().map(|c| (c, true))),
                PPart::Var { name, .. } if name == "?" || name == "#" => chars.push(('0', false)),
                PPart::Arith { .. }
                | PPart::Param {
                    op: ParamOp::Length,
                    ..
                } => chars.push(('0', false)),
                PPart::Var { quoted: false, .. }
                | PPart::Capture { quoted: false, .. }
                | PPart::Param { quoted: false, .. } => return true,
                PPart::Var { .. } | PPart::Capture { .. } | PPart::Param { .. } => {
                    chars.push(('\u{2}', false))
                }
            }
        }
        sem::has_pattern(&chars)
    }
}

/// kapsel's own exit codes. A command's status (0..=255) passes through
/// unchanged; built-ins never exit with one of these values, so a kapsel
/// failure is distinguishable from a built-in failure (REQ-KS-014).
pub mod exit {
    /// Bad command line (EX_USAGE).
    pub const USAGE: i32 = 64;
    /// The check stage refused the input: a parse error or a refuse finding.
    pub const REFUSED: i32 = 65;
    /// Internal error: compile or instantiate failed (EX_SOFTWARE).
    pub const INTERNAL: i32 = 70;
    /// Invalid or missing grants (EX_CONFIG).
    pub const GRANTS: i32 = 78;
    /// Command not found. Not reachable in v0.3: an unknown command is refused.
    pub const NOT_FOUND: i32 = 127;
}

/// The built-in command names (REQ-KS-025 plus the special built-ins). The
/// check stage accepts exactly these; the host implements exactly these.
#[rustfmt::skip]
pub const BUILTINS: &[&str] = &[
    // special
    ":", "true", "false", "cd", "export", "exit", "test", "[", "pwd",
    // first batch, measured (REQ-KS-025)
    "cat", "echo", "printf", "head", "tail", "wc", "ls", "mkdir", "cp", "mv", "rm", "grep", "sed",
    "sort", "uniq", "cut", "tr", "tee", "date", "seq", "sleep",
    // file edits and structured data without an interpreter (REQ-KS-063)
    "edit", "json", "yaml", "toml", "field", "lines", "base64", "sha256sum",
];

impl Plan {
    /// Every command node of the plan in the pre-order walk that numbers the
    /// WIT `site` ids (REQ-KS-060): and-or lists in order, pipeline stages in
    /// order, a command before the `$(...)` bodies in its words (command
    /// words, then redirections, then assignments), a `for`'s item words
    /// before its body, a `while`/`until` condition before its body, a `case`
    /// word, then each clause's patterns and body in order.
    /// Assignment-only commands are included. The compiled component passes
    /// index `i` to `site` before running `commands()[i]`; the same walk over
    /// the normalized plan gives the same indices.
    pub fn commands(&self) -> Vec<&Call> {
        let mut out = Vec::new();
        walk_list(&self.body, &mut out);
        out
    }
}

fn walk_list<'a>(list: &'a [PAndOr], out: &mut Vec<&'a Call>) {
    for ao in list {
        walk_pipeline(&ao.first, out);
        for (_, p) in &ao.rest {
            walk_pipeline(p, out);
        }
    }
}

fn walk_pipeline<'a>(p: &'a PPipeline, out: &mut Vec<&'a Call>) {
    for s in &p.stages {
        match s {
            PStage::Call(c) => {
                out.push(c);
                let redirect_words = c.redirects.iter().filter_map(|r| match &r.target {
                    PRedirectTarget::Word { word } | PRedirectTarget::Heredoc { body: word } => {
                        Some(word)
                    }
                    PRedirectTarget::Fd { .. } => None,
                });
                let words = c
                    .argv
                    .iter()
                    .chain(redirect_words)
                    .chain(c.assignments.iter().map(|(_, w)| w));
                for w in words {
                    walk_word(w, out);
                }
            }
            PStage::For { items, body, .. } => {
                items.iter().for_each(|w| walk_word(w, out));
                walk_list(body, out);
            }
            PStage::While {
                condition, body, ..
            } => {
                walk_list(condition, out);
                walk_list(body, out);
            }
            PStage::If {
                branches,
                else_body,
            } => {
                for b in branches {
                    walk_list(&b.condition, out);
                    walk_list(&b.body, out);
                }
                if let Some(e) = else_body {
                    walk_list(e, out);
                }
            }
            PStage::Brace { body } => walk_list(body, out),
            PStage::Case { word, clauses } => {
                walk_word(word, out);
                for c in clauses {
                    c.patterns.iter().for_each(|w| walk_word(w, out));
                    walk_list(&c.body, out);
                }
            }
        }
    }
}

fn walk_word<'a>(w: &'a PWord, out: &mut Vec<&'a Call>) {
    for p in &w.parts {
        if let PPart::Capture { body, .. } = p {
            walk_list(body, out);
        }
    }
}

/// Normalization for caching and attestation (REQ-KS-021).
///
/// Two inputs that differ only in whitespace, comments or layout produce the
/// same normalized plan, so they share one compiled module. The normalized
/// plan drops what does not change behaviour: `source_sha256`, every span and
/// the warnings. Grants stay, because they decide what the host allows.
impl Plan {
    pub fn normalized(&self) -> Plan {
        let mut p = self.clone();
        p.source_sha256 = String::new();
        p.warnings.clear();
        for item in &mut p.body {
            normalize_and_or(item);
        }
        p
    }

    /// Hex sha256 of the normalized plan's canonical JSON. This, with the
    /// compiler version and the WIT version, is the module cache key.
    pub fn normalized_sha256(&self) -> String {
        use sha2::{Digest, Sha256};
        let json = serde_json::to_vec(&self.normalized()).expect("plan serializes");
        let digest = Sha256::digest(&json);
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// The canonical bytes of a plan: what [`plan_digest`] hashes, and what a
/// proof certificate binds (kapsel#154).
///
/// The rule: the plan as parsed (not normalized, not the bytes of the file it
/// was read from), serialized by `serde_json` in compact form (no whitespace
/// outside strings), object keys in the order the Rust types declare their
/// fields, enum tags in the place serde puts them, optional fields that are
/// absent omitted exactly as [`Plan`]'s `Serialize` omits them. Every
/// collection in a plan is a `Vec` or a tuple, so no map iteration order is
/// involved. Two JSON files that parse to the same [`Plan`] (any whitespace,
/// any key order, keys the plan types do not have) have the same canonical
/// bytes; any change to a field of the plan changes them.
pub fn canonical_bytes(plan: &Plan) -> Vec<u8> {
    serde_json::to_vec(plan).expect("plan serializes")
}

/// The sha256 of [`canonical_bytes`]. Each proof query in
/// `crates/kapsel-compile/proofs/` asserts it as `plan_digest_hi` (bytes
/// 0..16, big-endian) and `plan_digest_lo` (bytes 16..32).
pub fn plan_digest(plan: &Plan) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(canonical_bytes(plan)).into()
}

fn normalize_and_or(a: &mut PAndOr) {
    normalize_pipeline(&mut a.first);
    for (_, p) in &mut a.rest {
        normalize_pipeline(p);
    }
}

fn normalize_pipeline(p: &mut PPipeline) {
    for stage in &mut p.stages {
        match stage {
            PStage::Call(call) => {
                call.span = Span::default();
                for w in &mut call.argv {
                    normalize_word(w);
                }
                for (_, w) in &mut call.assignments {
                    normalize_word(w);
                }
                for r in &mut call.redirects {
                    match &mut r.target {
                        PRedirectTarget::Word { word }
                        | PRedirectTarget::Heredoc { body: word } => normalize_word(word),
                        PRedirectTarget::Fd { .. } => {}
                    }
                }
            }
            PStage::For { items, body, .. } => {
                items.iter_mut().for_each(normalize_word);
                body.iter_mut().for_each(normalize_and_or);
            }
            PStage::While {
                condition, body, ..
            } => {
                condition.iter_mut().for_each(normalize_and_or);
                body.iter_mut().for_each(normalize_and_or);
            }
            PStage::If {
                branches,
                else_body,
            } => {
                for b in branches {
                    b.condition.iter_mut().for_each(normalize_and_or);
                    b.body.iter_mut().for_each(normalize_and_or);
                }
                if let Some(e) = else_body {
                    e.iter_mut().for_each(normalize_and_or);
                }
            }
            PStage::Brace { body } => body.iter_mut().for_each(normalize_and_or),
            PStage::Case { word, clauses } => {
                normalize_word(word);
                for c in clauses {
                    c.patterns.iter_mut().for_each(normalize_word);
                    c.body.iter_mut().for_each(normalize_and_or);
                }
            }
        }
    }
}

fn normalize_word(w: &mut PWord) {
    for part in &mut w.parts {
        if let PPart::Capture { body, .. } = part {
            body.iter_mut().for_each(normalize_and_or);
        }
    }
}

#[cfg(test)]
mod normalize_tests {
    use super::*;

    fn plan(source_hash: &str, span: Span, warn: bool) -> Plan {
        let call = Call {
            tool: Some(Tool::Builtin("echo".into())),
            argv: vec![PWord::literal("echo"), PWord::literal("hi")],
            assignments: vec![],
            redirects: vec![],
            span,
        };
        Plan {
            schema: PLAN_SCHEMA.into(),
            source_sha256: source_hash.into(),
            body: vec![PAndOr {
                first: PPipeline {
                    negated: false,
                    stages: vec![PStage::Call(call)],
                },
                rest: vec![],
            }],
            grants: Grants::default(),
            warnings: if warn {
                vec![Finding {
                    rule: "KS-R002".into(),
                    severity: Severity::Warn,
                    message: "m".into(),
                    span,
                    excerpt: "x".into(),
                    help: None,
                    notes: vec![],
                    related: vec![],
                }]
            } else {
                vec![]
            },
        }
    }

    #[test]
    fn layout_does_not_change_the_normalized_hash() {
        let a = plan("aaaa", Span::new(0, 7), false);
        let b = plan("bbbb", Span::new(2, 12), true);
        assert_ne!(a, b);
        assert_eq!(a.normalized_sha256(), b.normalized_sha256());
    }

    #[test]
    fn behaviour_changes_the_normalized_hash() {
        let a = plan("aaaa", Span::new(0, 7), false);
        let mut b = a.clone();
        if let PStage::Call(c) = &mut b.body[0].first.stages[0] {
            c.argv[1] = PWord::literal("ho");
        }
        assert_ne!(a.normalized_sha256(), b.normalized_sha256());
        let mut c = a.clone();
        c.grants.write.push("out".into());
        assert_ne!(a.normalized_sha256(), c.normalized_sha256());
    }
}

#[cfg(test)]
mod digest_tests {
    use super::*;

    fn fixture_text(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../testdata/kapsel/compile/{name}.plan.json"));
        std::fs::read_to_string(path).unwrap()
    }

    /// `v` as JSON with every object's keys in reverse sorted order and no
    /// whitespace, written here so the order does not depend on serde_json's
    /// map type.
    fn reversed(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                keys.reverse();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(k).unwrap());
                    out.push(':');
                    reversed(&m[k.as_str()], out);
                }
                out.push('}');
            }
            serde_json::Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    reversed(x, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }

    #[test]
    fn reformatting_and_reordering_keys_keeps_the_digest() {
        for name in ["for", "case", "arith"] {
            let text = fixture_text(name);
            let plan: Plan = serde_json::from_str(&text).unwrap();
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            let mut moved = String::new();
            reversed(&value, &mut moved);
            // The variant is another text: keys reordered, no whitespace.
            assert!(moved.starts_with("{\"warnings\""), "{name}: {moved:.40}");
            assert!(!moved.contains('\n'));
            let plan2: Plan = serde_json::from_str(&moved).unwrap();
            assert_eq!(plan_digest(&plan), plan_digest(&plan2), "{name}");
            assert_eq!(canonical_bytes(&plan), canonical_bytes(&plan2), "{name}");
            // Compact, and the fields in declaration order.
            let bytes = canonical_bytes(&plan);
            assert!(!bytes.contains(&b'\n'));
            assert!(bytes.starts_with(b"{\"schema\":\"kapsel.plan.v0\",\"source_sha256\":"));
        }
    }

    #[test]
    fn changing_one_step_changes_the_digest() {
        let plan: Plan = serde_json::from_str(&fixture_text("for")).unwrap();
        let mut changed = plan.clone();
        let PStage::For { items, .. } = &mut changed.body[0].first.stages[0] else {
            panic!("for.plan.json starts with a for loop");
        };
        items[0] = PWord::literal("z");
        assert_ne!(plan, changed);
        assert_ne!(plan_digest(&plan), plan_digest(&changed));
        // Control: an unchanged copy has the same digest.
        assert_eq!(plan_digest(&plan), plan_digest(&plan.clone()));
    }
}
