//! Rule `pull-request-target` (REQ-KS-066, kapsel#159).
//!
//! A workflow whose parsed `on:` includes `pull_request_target` (the scalar,
//! a list item or a map key; comments and other strings do not count) fails
//! unless `.github/kapsel-scan.toml` has an allow entry for it. An allowed
//! workflow passes only if every job that the trigger can reach meets the four
//! guard properties:
//!
//! 1. a job-level `if:` restricts the actor (`github.actor == '<name>'`);
//! 2. an `actions/checkout` step does not check out the pull request head:
//!    its `ref:` and `repository:` are literals or name the base;
//! 3. no `run:` block holds a `${{ }}` expression;
//! 4. no `secrets.*` other than `GITHUB_TOKEN` is used.
//!
//! An allow entry that matches no `pull_request_target` workflow fails, so
//! stale entries do not pile up. Finding no such workflow is a pass.
//!
//! Not covered: `${{ }}` in `shell:`, container or docker `args:`/`options:` and
//! github-script `script:` (docs/scanner-phase0.md).

use std::path::Path;

use rivet_yaml::Value;
use rivet_yaml::cst::{SyntaxKind, SyntaxNode, parse as cst_parse};

use crate::expr::{E, Template, V, parse, template};
use crate::{Report, Site, workflow_files};

pub const RULE: &str = "pull-request-target";
pub const TRIGGER: &str = "pull_request_target";
/// The allow file, relative to the repository root.
pub const CONFIG: &str = ".github/kapsel-scan.toml";
const WORKFLOWS: &str = ".github/workflows/";

/// One allow entry of the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allow {
    /// The workflow's file name in `.github/workflows`.
    pub workflow: String,
    pub justification: String,
    /// 1-based line in the config file.
    pub line: usize,
}

fn line_of(src: &str, off: usize) -> usize {
    src[..off.min(src.len())].matches('\n').count() + 1
}

/// Read the allow entries from the config text. Errors fail the rule.
pub fn parse_config(src: &str) -> Result<Vec<Allow>, Vec<String>> {
    let doc = toml_edit::Document::parse(src).map_err(|e| {
        let at = e.span().map(|s| line_of(src, s.start)).unwrap_or(1);
        vec![format!(
            "{CONFIG}:{at}: cannot read as TOML: {}",
            e.message()
        )]
    })?;
    // Other top-level tables belong to other rules and are not read here.
    let Some(section) = doc.as_table().get(RULE) else {
        return Ok(Vec::new());
    };
    let sline = section.span().map(|s| line_of(src, s.start)).unwrap_or(1);
    let Some(section) = section.as_table_like() else {
        return Err(vec![format!("{CONFIG}:{sline}: `{RULE}` must be a table")]);
    };
    let mut errors = Vec::new();
    let mut out: Vec<Allow> = Vec::new();
    for (k, _) in section.iter() {
        if k != "allow" {
            errors.push(format!(
                "{CONFIG}:{sline}: unknown key `{RULE}.{k}` (only `allow`)"
            ));
        }
    }
    let mut entries: Vec<(&dyn toml_edit::TableLike, usize)> = Vec::new();
    match section.get("allow") {
        None => {}
        Some(toml_edit::Item::ArrayOfTables(a)) => {
            for t in a.iter() {
                let l = t.span().map(|s| line_of(src, s.start)).unwrap_or(sline);
                entries.push((t, l));
            }
        }
        Some(toml_edit::Item::Value(toml_edit::Value::Array(a))) => {
            for v in a.iter() {
                let l = v.span().map(|s| line_of(src, s.start)).unwrap_or(sline);
                match v.as_inline_table() {
                    Some(t) => entries.push((t, l)),
                    None => errors.push(format!(
                        "{CONFIG}:{l}: an allow entry must be a table with `workflow` and `justification`"
                    )),
                }
            }
        }
        Some(_) => errors.push(format!(
            "{CONFIG}:{sline}: `{RULE}.allow` must be an array of tables (`[[{RULE}.allow]]`)"
        )),
    }
    for (t, l) in entries {
        for (k, _) in t.iter() {
            if k != "workflow" && k != "justification" {
                errors.push(format!(
                    "{CONFIG}:{l}: unknown key `{k}` in an allow entry (only `workflow`, `justification`)"
                ));
            }
        }
        let s = |k: &str| t.get(k).and_then(|i| i.as_str()).map(str::to_string);
        let Some(w) = s("workflow") else {
            errors.push(format!(
                "{CONFIG}:{l}: allow entry has no `workflow` string"
            ));
            continue;
        };
        let name = w.strip_prefix(WORKFLOWS).unwrap_or(&w).to_string();
        if name.is_empty() || name.contains('/') || name.contains('\\') {
            errors.push(format!(
                "{CONFIG}:{l}: `workflow = \"{w}\"` must be a file name in {WORKFLOWS}"
            ));
            continue;
        }
        let just = s("justification").unwrap_or_default();
        if just.trim().is_empty() || just.contains('\n') || just.contains('\r') {
            errors.push(format!(
                "{CONFIG}:{l}: allow entry `{name}` needs a one-line, non-empty `justification`"
            ));
            continue;
        }
        if let Some(d) = out.iter().find(|a| a.workflow == name) {
            errors.push(format!(
                "{CONFIG}:{l}: second allow entry for `{name}` (first at line {})",
                d.line
            ));
            continue;
        }
        out.push(Allow {
            workflow: name,
            justification: just.trim().to_string(),
            line: l,
        });
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// Does the parsed `on:` include `pull_request_target`? Scalar, list or map key.
pub fn triggers(doc: &Value) -> bool {
    let is = |v: &Value| v.as_str() == Some(TRIGGER);
    match doc.get("on") {
        Some(v) if is(v) => true,
        Some(Value::Sequence(s)) => s.iter().any(is),
        Some(Value::Mapping(m)) => m.iter().any(|(k, _)| is(k)),
        _ => false,
    }
}

/// A step in a path through the YAML: a mapping key or a sequence index.
#[derive(Debug, Clone, Copy)]
enum Seg<'a> {
    K(&'a str),
    I(usize),
}

/// Lines of YAML paths, from the lossless CST.
struct Lines<'s> {
    src: &'s str,
    root: SyntaxNode,
}

fn unquote(s: &str) -> &str {
    s.trim().trim_matches(|c| c == '"' || c == '\'')
}

impl<'s> Lines<'s> {
    fn new(src: &'s str) -> Self {
        let (green, _) = cst_parse(src);
        Lines {
            src,
            root: SyntaxNode::new_root(green),
        }
    }

    fn line(&self, n: &SyntaxNode) -> usize {
        // A mapping entry is placed at its key; anything else at its first
        // non-trivia token.
        let start = n
            .descendants_with_tokens()
            .filter_map(|e| e.into_token())
            .find(|t| {
                !matches!(
                    t.kind(),
                    SyntaxKind::Whitespace | SyntaxKind::Newline | SyntaxKind::Comment
                )
            })
            .map(|t| t.text_range().start())
            .unwrap_or(n.text_range().start());
        line_of(self.src, start.into())
    }

    /// The block or flow collection under a value or sequence item.
    fn container(n: &SyntaxNode) -> Option<SyntaxNode> {
        n.children().find(|c| {
            matches!(
                c.kind(),
                SyntaxKind::Mapping | SyntaxKind::Sequence | SyntaxKind::FlowSequence
            )
        })
    }

    /// The deepest CST node the path reaches (an entry or a sequence item);
    /// the document root when not even the first step is found. An alias or
    /// any other form the walk cannot follow stops it at the last node found,
    /// so the reported line is that of the nearest enclosing key.
    fn node(&self, path: &[Seg]) -> SyntaxNode {
        let mut at = self.root.clone();
        let mut best = self.root.clone();
        for seg in path {
            let Some(c) = Self::container(&at) else {
                break;
            };
            let next = match seg {
                Seg::K(k) => c
                    .children()
                    .filter(|e| e.kind() == SyntaxKind::MappingEntry)
                    .find(|e| {
                        e.children()
                            .find(|x| x.kind() == SyntaxKind::Key)
                            .is_some_and(|key| unquote(&key.text().to_string()) == *k)
                    }),
                Seg::I(i) => c
                    .children()
                    .filter(|e| e.kind() == SyntaxKind::SequenceItem)
                    .nth(*i),
            };
            let Some(next) = next else {
                break;
            };
            best = next.clone();
            at = match seg {
                Seg::K(_) => match next.children().find(|x| x.kind() == SyntaxKind::Value) {
                    Some(v) => v,
                    None => break,
                },
                Seg::I(_) => next,
            };
        }
        best
    }

    fn at(&self, path: &[Seg]) -> usize {
        self.line(&self.node(path))
    }

    /// The line of the first `needle` inside the node at `path`, outside
    /// comments; the node's own line when there is none.
    fn find(&self, path: &[Seg], needle: &str) -> usize {
        let n = self.node(path);
        for t in n
            .descendants_with_tokens()
            .filter_map(|e| e.into_token())
            .filter(|t| t.kind() != SyntaxKind::Comment)
        {
            if let Some(p) = t.text().find(needle) {
                let off: usize = t.text_range().start().into();
                return line_of(self.src, off + p);
            }
        }
        self.line(&n)
    }

    /// The line of the `pull_request_target` trigger under `on:`.
    fn trigger(&self) -> usize {
        let on = self.node(&[Seg::K("on")]);
        for t in on.descendants_with_tokens().filter_map(|e| e.into_token()) {
            if t.kind() != SyntaxKind::Comment && unquote(t.text()) == TRIGGER {
                return line_of(self.src, t.text_range().start().into());
            }
        }
        self.line(&on)
    }
}

/// `github.actor` and `github.triggering_actor` name who started the run.
fn actor_prop(e: &E) -> bool {
    matches!(e, E::Prop(p) if p == "github.actor" || p == "github.triggering_actor")
}

fn literal(e: &E) -> Option<&str> {
    match e {
        E::Lit(V::Str(s)) => Some(s),
        _ => None,
    }
}

/// `a == 'lit'` or `'lit' == a` with `a` matching `is`: the literal.
fn eq_lit(e: &E, is: impl Fn(&E) -> bool) -> Option<(&str, bool)> {
    match e {
        E::Eq(a, b, neg) if is(a) => literal(b).map(|s| (s, *neg)),
        E::Eq(a, b, neg) if is(b) => literal(a).map(|s| (s, *neg)),
        _ => None,
    }
}

/// True if the condition is false whenever the actor is not a named one:
/// one conjunct pins the actor, or every disjunct does.
fn restricts_actor(e: &E) -> bool {
    match e {
        E::And(a, b) => restricts_actor(a) || restricts_actor(b),
        E::Or(a, b) => restricts_actor(a) && restricts_actor(b),
        _ => matches!(eq_lit(e, actor_prop), Some((s, false)) if !s.trim().is_empty()),
    }
}

/// True if the condition is false for a `pull_request_target` run, so the job
/// is not reachable from that trigger.
fn excludes_trigger(e: &E) -> bool {
    match e {
        E::And(a, b) => excludes_trigger(a) || excludes_trigger(b),
        E::Or(a, b) => excludes_trigger(a) && excludes_trigger(b),
        E::Lit(V::Bool(false)) => true,
        _ => match eq_lit(e, |x| matches!(x, E::Prop(p) if p == "github.event_name")) {
            Some((s, neg)) => s.eq_ignore_ascii_case(TRIGGER) == neg,
            None => false,
        },
    }
}

/// `${{ }}` bodies in a string, in order.
fn bodies(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find("${{") {
        let after = &rest[i + 3..];
        match after.find("}}") {
            Some(j) => {
                out.push(&after[..j]);
                rest = &after[j + 2..];
            }
            None => {
                out.push(after);
                break;
            }
        }
    }
    out
}

/// Uses of the `secrets` context other than `secrets.GITHUB_TOKEN` in one
/// expression body, as written.
fn bad_secrets(body: &str) -> Vec<String> {
    let b = body.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b'.';
    let mut out = Vec::new();
    // Search outside string literals: `'secrets'` is text, not the context.
    // Literal bytes become spaces, so offsets stay those of `body`.
    let mut lower = body.to_ascii_lowercase().into_bytes();
    let mut in_str = false;
    for c in lower.iter_mut() {
        if *c == b'\'' {
            // `''` inside a literal toggles twice and stays inside.
            in_str = !in_str;
        } else if in_str {
            *c = b' ';
        }
    }
    let lower = String::from_utf8_lossy(&lower).into_owned();
    let mut from = 0;
    while let Some(p) = lower[from..].find("secrets") {
        let i = from + p;
        let end = i + "secrets".len();
        from = end;
        if (i > 0 && word(b[i - 1])) || b.get(end).is_some_and(|c| word(*c) && *c != b'.') {
            continue;
        }
        let tail = body[end..].trim_start();
        let ok = if let Some(r) = tail.strip_prefix('.') {
            let name: String = r
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            name.eq_ignore_ascii_case("GITHUB_TOKEN")
        } else if let Some(r) = tail.strip_prefix('[') {
            let r = r.trim_start();
            r.strip_prefix('\'')
                .and_then(|r| r.split_once('\''))
                .is_some_and(|(n, after)| {
                    n.eq_ignore_ascii_case("GITHUB_TOKEN") && after.trim_start().starts_with(']')
                })
        } else {
            false
        };
        if !ok {
            let shown: String = body[i..]
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != ')' && *c != ',')
                .collect();
            out.push(shown);
        }
    }
    out
}

/// Expressions that name the base of the pull request or the run's own
/// commit; a checkout `ref:` or `repository:` may use only these.
const BASE: &[&str] = &[
    "github.sha",
    "github.ref",
    "github.ref_name",
    "github.base_ref",
    "github.repository",
    "github.event.pull_request.base.sha",
    "github.event.pull_request.base.ref",
    "github.event.pull_request.base.repo.full_name",
    "github.event.repository.full_name",
    "github.event.repository.default_branch",
];

/// Why a checkout input does not name the base, if it does not.
fn not_base(v: &Value) -> Option<String> {
    let s = match v {
        Value::String(s) => s,
        Value::Null | Value::Bool(_) | Value::Number(_) => return None,
        _ => return Some("is not a scalar".into()),
    };
    for b in bodies(s) {
        let t = b.trim().to_ascii_lowercase();
        if BASE.contains(&t.as_str()) {
            continue;
        }
        return Some(
            if t.contains("pull_request.head") || t.contains("head_ref") {
                format!("names the pull request head (`${{{{ {} }}}}`)", b.trim())
            } else {
                format!(
                    "`${{{{ {} }}}}` is not known to name the base (fail closed)",
                    b.trim()
                )
            },
        );
    }
    None
}

fn is_checkout(step: &Value) -> bool {
    step.get("uses")
        .and_then(|u| u.as_str())
        .map(|u| u.trim().to_ascii_lowercase())
        .is_some_and(|u| u == "actions/checkout" || u.starts_with("actions/checkout@"))
}

struct Ctx<'a, 's> {
    file: &'a str,
    lines: &'a Lines<'s>,
    out: Vec<Site>,
}

impl Ctx<'_, '_> {
    fn fail(&mut self, line: usize, job: &str, what: &str) {
        self.out.push(Site {
            file: self.file.to_string(),
            line,
            ok: false,
            reason: Some(format!("job `{job}`: {what}")),
        });
    }

    /// Guard 2, fail closed: an `INPUT_REF` or `INPUT_REPOSITORY` env key (any
    /// case) may override checkout's input, so it fails whatever its value.
    fn input_env(&mut self, job: &str, env: Option<&Value>, path: &[Seg]) {
        match env {
            None => {}
            Some(Value::Mapping(m)) => {
                for (k, _) in m.iter() {
                    let Some(key) = k.as_str() else { continue };
                    let up = key.to_ascii_uppercase();
                    if up == "INPUT_REF" || up == "INPUT_REPOSITORY" {
                        let mut p = path.to_vec();
                        p.push(Seg::K(key));
                        let line = self.lines.at(&p);
                        self.fail(
                            line,
                            job,
                            &format!(
                                "guard 2 (checkout): env `{key}` may override the checkout input"
                            ),
                        );
                    }
                }
            }
            Some(_) => {
                let line = self.lines.at(path);
                self.fail(
                    line,
                    job,
                    "guard 2 (checkout): `env:` is not a mapping; INPUT_REF cannot be ruled out",
                );
            }
        }
    }

    /// Property 4 over every string value under `v`.
    fn secrets(&mut self, job: &str, v: &Value, path: &mut Vec<String>) {
        match v {
            Value::String(s) => {
                let key = path.last().map(String::as_str).unwrap_or("");
                // `if:` is an expression with or without `${{ }}`.
                let bs = if key == "if" && !s.contains("${{") {
                    vec![s.as_str()]
                } else {
                    bodies(s)
                };
                let bad: Vec<String> = bs.into_iter().flat_map(bad_secrets).collect();
                let inherit = key == "secrets" && s.trim() == "inherit" && path.len() == 1;
                if !bad.is_empty() || inherit {
                    let line = self.lines.find(&to_segs(job, path), "secrets");
                    let what = if inherit {
                        "guard 4 (secrets): `secrets: inherit` passes every secret".to_string()
                    } else {
                        format!(
                            "guard 4 (secrets): uses `{}`; only secrets.GITHUB_TOKEN is allowed",
                            bad.join("`, `")
                        )
                    };
                    self.fail(line, job, &what);
                }
            }
            Value::Sequence(s) => {
                for (i, x) in s.iter().enumerate() {
                    path.push(format!("#{i}"));
                    self.secrets(job, x, path);
                    path.pop();
                }
            }
            Value::Mapping(m) => {
                for (k, x) in m.iter() {
                    let k = k.as_str().unwrap_or("?").to_string();
                    path.push(k);
                    self.secrets(job, x, path);
                    path.pop();
                }
            }
            Value::Tagged(t) => self.secrets(job, &t.value, path),
            _ => {}
        }
    }
}

/// `jobs.<job>.<path>` as CST path segments; `#n` is a sequence index. The
/// pseudo-job `(workflow)` is the top level.
fn to_segs<'p>(job: &'p str, p: &'p [String]) -> Vec<Seg<'p>> {
    let mut v = Vec::new();
    if job != WORKFLOW_SCOPE {
        v.push(Seg::K("jobs"));
        v.push(Seg::K(job));
    }
    for s in p {
        match s.strip_prefix('#').and_then(|n| n.parse().ok()) {
            Some(i) => v.push(Seg::I(i)),
            None => v.push(Seg::K(s)),
        }
    }
    v
}

const WORKFLOW_SCOPE: &str = "(workflow)";

/// Check one job of an allowed workflow; findings go to `cx`.
/// `wf_env` is the workflow-level `env:`, which every job inherits.
fn check_job(cx: &mut Ctx, name: &str, job: &Value, wf_env: Option<&Value>) {
    let lines = cx.lines;
    let job_line = lines.at(&[Seg::K("jobs"), Seg::K(name)]);
    if job.as_mapping().is_none() {
        cx.fail(
            job_line,
            name,
            "the job is not a mapping and cannot be checked",
        );
        return;
    }
    // 1. actor-restricting job-level `if:`
    let cond = match job.get("if") {
        None => Err("guard 1 (actor): no job-level `if:` restricts the actor".to_string()),
        Some(Value::Bool(false)) => return,
        Some(Value::String(s)) => match template(s) {
            Ok(Template::Plain(t)) | Ok(Template::Expr(t)) => {
                parse(&t).map_err(|e| format!("guard 1 (actor): cannot read the job `if:`: {e}"))
            }
            Err(e) => Err(format!("guard 1 (actor): cannot read the job `if:`: {e}")),
        },
        Some(_) => Err("guard 1 (actor): the job `if:` does not restrict the actor".to_string()),
    };
    let if_line = lines.at(&[Seg::K("jobs"), Seg::K(name), Seg::K("if")]);
    match cond {
        Ok(e) if excludes_trigger(&e) => return,
        Ok(e) if restricts_actor(&e) => {}
        Ok(_) => cx.fail(
            if_line,
            name,
            "guard 1 (actor): the job `if:` does not restrict the actor \
             (e.g. github.actor == 'dependabot[bot]')",
        ),
        Err(m) => cx.fail(if_line, name, &m),
    }
    // A reusable-workflow call: its steps are in another file.
    if job.get("uses").is_some() {
        cx.fail(
            lines.at(&[Seg::K("jobs"), Seg::K(name), Seg::K("uses")]),
            name,
            "guards 2-3 (steps): the job calls a reusable workflow; its steps cannot be checked here",
        );
    }
    let steps = match job.get("steps") {
        None => &[][..],
        Some(Value::Sequence(s)) => &s[..],
        Some(_) => {
            cx.fail(
                lines.at(&[Seg::K("jobs"), Seg::K(name), Seg::K("steps")]),
                name,
                "guards 2-3 (steps): `steps:` is not a list and cannot be checked",
            );
            &[][..]
        }
    };
    let mut checkouts = 0usize;
    for (i, step) in steps.iter().enumerate() {
        let base = [Seg::K("jobs"), Seg::K(name), Seg::K("steps"), Seg::I(i)];
        if step.as_mapping().is_none() {
            cx.fail(
                lines.at(&base),
                name,
                "guards 2-3 (steps): a step is not a mapping and cannot be checked",
            );
            continue;
        }
        // 2. checkout of the base only
        if is_checkout(step) {
            // The runner exports inputs as INPUT_<NAME uppercased>, so `REF:`
            // reaches checkout as `ref`: compare names case-insensitively.
            match step.get("with") {
                None => {}
                Some(Value::Mapping(w)) => {
                    for (k, v) in w.iter() {
                        let Some(key) = k.as_str() else { continue };
                        let lk = key.to_ascii_lowercase();
                        if lk != "ref" && lk != "repository" {
                            continue;
                        }
                        if let Some(why) = not_base(v) {
                            let mut p = base.to_vec();
                            p.extend([Seg::K("with"), Seg::K(key)]);
                            cx.fail(
                                lines.at(&p),
                                name,
                                &format!("guard 2 (checkout): `{key}:` {why}"),
                            );
                        }
                    }
                }
                Some(_) => {
                    let mut p = base.to_vec();
                    p.push(Seg::K("with"));
                    cx.fail(
                        lines.at(&p),
                        name,
                        "guard 2 (checkout): `with:` is not a mapping and cannot be checked",
                    );
                }
            }
            let mut p: Vec<Seg> = base.to_vec();
            p.push(Seg::K("env"));
            cx.input_env(name, step.get("env"), &p);
            checkouts += 1;
        }
        // 3. no `${{ }}` in run:
        if let Some(run) = step.get("run") {
            let text = match run {
                Value::String(s) => Some(s.as_str()),
                _ => None,
            };
            if text.is_none_or(|s| s.contains("${{")) {
                let mut p = base.to_vec();
                p.push(Seg::K("run"));
                cx.fail(
                    lines.find(&p, "${{"),
                    name,
                    "guard 3 (run): a `${{ }}` expression in a run: block; pass it through env:",
                );
            }
        }
    }
    if checkouts > 0 {
        cx.input_env(
            name,
            job.get("env"),
            &[Seg::K("jobs"), Seg::K(name), Seg::K("env")],
        );
        cx.input_env(name, wf_env, &[Seg::K("env")]);
    }
    // 4. secrets
    cx.secrets(name, job, &mut Vec::new());
}

/// Rule `pull-request-target` for one workflow file. `allowed` says whether
/// the config has an entry for it. Returns whether the file triggers on
/// `pull_request_target`.
pub fn prt_file(name: &str, src: &str, allowed: bool, rep: &mut Report) -> bool {
    let doc: Value = match rivet_yaml::from_str(src) {
        Ok(d) => d,
        Err(e) => {
            rep.errors
                .push(format!("{name}: cannot read as one YAML document: {e}"));
            // Unknown: an allow entry for it is not stale.
            return true;
        }
    };
    if !triggers(&doc) {
        return false;
    }
    let lines = Lines::new(src);
    let trig = lines.trigger();
    if !allowed {
        rep.sites.push(Site {
            file: name.to_string(),
            line: trig,
            ok: false,
            reason: Some(format!(
                "triggers on pull_request_target with no allow entry in {CONFIG}"
            )),
        });
        return true;
    }
    let mut cx = Ctx {
        file: name,
        lines: &lines,
        out: Vec::new(),
    };
    // Workflow-level keys every job inherits (`env`, `defaults`, ...).
    if let Some(m) = doc.as_mapping() {
        for (k, v) in m.iter() {
            let k = k.as_str().unwrap_or("?");
            if k == "jobs" || k == "on" {
                continue;
            }
            cx.secrets(WORKFLOW_SCOPE, v, &mut vec![k.to_string()]);
        }
    }
    match doc.get("jobs").and_then(|j| j.as_mapping()) {
        Some(jobs) => {
            for (k, job) in jobs.iter() {
                let k = k.as_str().unwrap_or("?").to_string();
                check_job(&mut cx, &k, job, doc.get("env"));
            }
        }
        None => cx.fail(
            lines.at(&[Seg::K("jobs")]),
            WORKFLOW_SCOPE,
            "no `jobs:` mapping to check",
        ),
    }
    if cx.out.is_empty() {
        rep.sites.push(Site {
            file: name.to_string(),
            line: trig,
            ok: true,
            reason: None,
        });
    } else {
        cx.out.sort_by_key(|s| s.line);
        rep.sites.extend(cx.out);
    }
    true
}

/// Rule `pull-request-target` over `<root>/.github/workflows` with the allow
/// entries of `<root>/.github/kapsel-scan.toml`.
pub fn pull_request_target(root: &Path) -> Report {
    let mut rep = Report {
        rule: RULE,
        ..Report::default()
    };
    let allows = match std::fs::read_to_string(root.join(CONFIG)) {
        Ok(src) => match parse_config(&src) {
            Ok(a) => a,
            Err(errs) => {
                rep.errors.extend(errs);
                Vec::new()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            rep.errors.push(format!("{CONFIG}: {e}"));
            Vec::new()
        }
    };
    let mut matched = vec![false; allows.len()];
    for p in workflow_files(root) {
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("?")
            .to_string();
        let idx = allows.iter().position(|a| a.workflow == name);
        let src = match std::fs::read_to_string(&p) {
            Ok(s) => s,
            Err(e) => {
                rep.errors.push(format!("{name}: {e}"));
                if let Some(i) = idx {
                    matched[i] = true;
                }
                continue;
            }
        };
        if prt_file(&name, &src, idx.is_some(), &mut rep)
            && let Some(i) = idx
        {
            matched[i] = true;
        }
    }
    for (a, m) in allows.iter().zip(matched) {
        if !m {
            rep.sites.push(Site {
                file: CONFIG.to_string(),
                line: a.line,
                ok: false,
                reason: Some(format!(
                    "stale allow entry: `{}` is not a workflow in {WORKFLOWS} that triggers on pull_request_target",
                    a.workflow
                )),
            });
        }
    }
    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_other_than_github_token_are_found() {
        assert!(bad_secrets(" secrets.GITHUB_TOKEN ").is_empty());
        assert!(bad_secrets(" secrets.github_token ").is_empty());
        assert!(bad_secrets(" secrets['GITHUB_TOKEN'] ").is_empty());
        assert_eq!(bad_secrets(" secrets.NPM_TOKEN "), ["secrets.NPM_TOKEN"]);
        assert_eq!(
            bad_secrets(" secrets.GITHUB_TOKENX "),
            ["secrets.GITHUB_TOKENX"]
        );
        assert_eq!(bad_secrets(" toJSON(secrets) "), ["secrets"]);
        assert_eq!(bad_secrets(" secrets['X'] "), ["secrets['X']"]);
        assert!(bad_secrets(" github.event.secrets_count ").is_empty());
        assert!(bad_secrets(" inputs.mysecrets ").is_empty());
        // Review 1 #4: text inside a string literal is not the context
        // (planted: the literal; control: the context beside a literal).
        assert!(bad_secrets(" contains(github.event.pull_request.title, 'secrets') ").is_empty());
        assert!(bad_secrets(" 'it''s secrets.X' == 'a' ").is_empty());
        assert_eq!(
            bad_secrets(" contains(secrets.X, 'secrets') "),
            ["secrets.X"]
        );
    }

    #[test]
    fn the_object_filter_is_a_path_segment_only() {
        // Review 1 #5: planted `.*` in a property path parses; controls: a
        // `*` anywhere else is still refused.
        assert!(parse("contains(github.event.pull_request.labels.*.name, 'automerge')").is_ok());
        assert!(parse("github.event.pull_request.labels.*").is_ok());
        for bad in ["a * b", "github.*x", "github.x*", "github.**", "*.name"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn actor_restriction_and_reachability() {
        let r = |s: &str| restricts_actor(&parse(s).unwrap());
        assert!(r("github.actor == 'dependabot[bot]'"));
        assert!(r("'dependabot[bot]' == github.actor"));
        assert!(r("github.actor == 'a' && github.repository == 'x/y'"));
        assert!(r("github.actor == 'a' || github.triggering_actor == 'b'"));
        assert!(!r("github.actor == 'a' || true"));
        assert!(!r("github.actor != 'a'"));
        assert!(!r("!(github.actor == 'a')"));
        assert!(!r("github.actor == ''"));
        assert!(!r("contains(github.actor, 'bot')"));
        let x = |s: &str| excludes_trigger(&parse(s).unwrap());
        assert!(x("github.event_name == 'push'"));
        assert!(x("github.event_name != 'pull_request_target'"));
        assert!(!x("github.event_name == 'pull_request_target'"));
        assert!(!x("github.event_name == 'push' || github.actor == 'a'"));
    }

    #[test]
    fn checkout_inputs_must_name_the_base() {
        let s = |t: &str| not_base(&Value::String(t.into()));
        assert!(s("main").is_none());
        assert!(s("${{ github.sha }}").is_none());
        assert!(s("${{ github.event.pull_request.base.sha }}").is_none());
        assert!(s("${{ github.event.pull_request.head.sha }}").is_some());
        assert!(s("${{ github.head_ref }}").is_some());
        assert!(s("refs/pull/${{ github.event.number }}/merge").is_some());
    }

    #[test]
    fn config_entries_are_validated() {
        let ok = parse_config(
            "[[pull-request-target.allow]]\nworkflow = \".github/workflows/a.yml\"\njustification = \"why\"\n",
        )
        .unwrap();
        assert_eq!(ok[0].workflow, "a.yml");
        assert_eq!(ok[0].line, 1);
        let inline =
            parse_config("[pull-request-target]\nallow = [\n  { workflow = \"b.yml\", justification = \"j\" },\n]\n")
                .unwrap();
        assert_eq!(inline[0].workflow, "b.yml");
        assert_eq!(inline[0].line, 3);
        for bad in [
            "[[pull-request-target.allow]]\nworkflow = \"a.yml\"\n",
            "[[pull-request-target.allow]]\nworkflow = \"a.yml\"\njustification = \"\"\n",
            "[[pull-request-target.allow]]\nworkflow = \"a.yml\"\njustification = \"\"\"x\ny\"\"\"\n",
            "[[pull-request-target.allow]]\nworkflow = \"../a.yml\"\njustification = \"j\"\n",
            "[[pull-request-target.allow]]\nworkflow = \"a.yml\"\njustification = \"j\"\nextra = 1\n",
            "[pull-request-target]\nallow = 1\n",
            "[pull-request-target]\nallowed = []\n",
            "[[pull-request-target.allow]]\nworkflow = \"a.yml\"\njustification = \"j\"\n\
             [[pull-request-target.allow]]\nworkflow = \"a.yml\"\njustification = \"k\"\n",
            "not toml = = 1",
        ] {
            assert!(parse_config(bad).is_err(), "{bad:?}");
        }
        assert!(parse_config("[other-rule]\nx = 1\n").unwrap().is_empty());
    }
}
