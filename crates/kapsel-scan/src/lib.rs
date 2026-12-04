//! kapsel-scan: an offline scanner over a repository's `.github/workflows`.
//!
//! Rule 1 is `fork-guard`, the Rust port of the former
//! `scripts/check_selfhosted_fork_guard.py` (REQ-KS-015, REQ-KS-064). The
//! workflow structure is read with rivet-yaml (DD-KS-014). A `runs-on` that
//! can select `self-hosted` must not be able to do so for a fork PR: the
//! `${{ }}` expression is evaluated with `event_name == 'pull_request'`, a head
//! repository that differs from this one, and `strategy.matrix` values
//! enumerated (see [`expr`]). Anything not understood fails.
//!
//! Against the old script this is stricter where the script's line regex is
//! blind and wider where a guard is semantically correct but not byte-equal
//! to the one text form; see `tests/equivalence.rs` for the classified table.
//!
//! Rule `pull-request-target` ([`prt`], REQ-KS-066) fails on a workflow that
//! triggers on `pull_request_target` unless `.github/kapsel-scan.toml` allows it
//! and every job meets four guard properties.

pub mod expr;
pub mod prt;
pub mod runs;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rivet_yaml::Value;
use rivet_yaml::cst::{SyntaxKind, SyntaxNode, parse as cst_parse};

use crate::expr::{
    Template, V, eval, hosted_label, matrix_keys, parse, selects_non_hosted, template,
};

pub const RULES: &[&str] = &["fork-guard", "pull-request-target", "run-blocks"];

/// Rules run when none is named: `run-blocks` is advisory (Phase 0) and opt-in;
/// `pull-request-target` is opt-in so a pinned caller chooses when it gates.
pub const DEFAULT_RULES: &[&str] = &["fork-guard"];

/// Printed after the fork-guard FAIL summary: only the `runs-on` value is
/// evaluated, so a job-level `if:` does not count as the guard.
pub const GUARD_HELP: &str = "help: the guard must be in the runs-on value; a job-level `if:` is not \
evaluated. Use runs-on: ${{ (github.event_name != 'pull_request' || \
github.event.pull_request.head.repo.full_name == github.repository) && \
fromJSON('[\"self-hosted\", ...]') || 'ubuntu-latest' }}\n";

/// One self-hosted `runs-on` found in a workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub file: String,
    pub line: usize,
    pub ok: bool,
    /// Why it failed (JSON output only; the text output keeps the script's format).
    pub reason: Option<String>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub rule: &'static str,
    pub sites: Vec<Site>,
    /// Files that could not be read or parsed: always a failure (fail closed).
    pub errors: Vec<String>,
}

impl Report {
    pub fn bad(&self) -> usize {
        self.sites.iter().filter(|s| !s.ok).count()
    }

    pub fn passed(&self) -> bool {
        // `pull-request-target` has nothing that must exist: none found passes.
        (!self.sites.is_empty() || self.rule == prt::RULE)
            && self.bad() == 0
            && self.errors.is_empty()
    }

    /// Text in the old script's format: `(stdout, stderr, exit code)`.
    pub fn render(&self) -> (String, String, i32) {
        if self.rule == prt::RULE {
            return self.render_prt();
        }
        let mut out = String::new();
        for s in &self.sites {
            let tag = if s.ok { "ok  " } else { "FAIL" };
            out.push_str(&format!("{tag}  {}:{}\n", s.file, s.line));
        }
        let mut err = String::new();
        for e in &self.errors {
            err.push_str(&format!("FAIL  {e}\n"));
        }
        if self.sites.is_empty() && self.errors.is_empty() {
            err.push_str("FAIL  no self-hosted job found: this check compared nothing\n");
            return (out, err, 1);
        }
        if self.bad() > 0 {
            err.push_str(&format!(
                "FAIL  {} self-hosted job(s) without the fail-closed fork guard, \
                 or in a pull_request_target workflow\n",
                self.bad()
            ));
            err.push_str(GUARD_HELP);
            return (out, err, 1);
        }
        if !self.errors.is_empty() {
            return (out, err, 1);
        }
        out.push_str(&format!(
            "{} self-hosted job(s), each with the fail-closed fork guard\n",
            self.sites.len()
        ));
        (out, err, 0)
    }

    /// `pull-request-target` text: fork-guard's `ok`/`FAIL  file:line`, then
    /// for a failure the job and the guard property. Same exit codes, except
    /// that finding no `pull_request_target` workflow is a pass.
    fn render_prt(&self) -> (String, String, i32) {
        let mut out = String::new();
        for s in &self.sites {
            let tag = if s.ok { "ok  " } else { "FAIL" };
            match &s.reason {
                Some(r) => out.push_str(&format!("{tag}  {}:{}  {r}\n", s.file, s.line)),
                None => out.push_str(&format!("{tag}  {}:{}\n", s.file, s.line)),
            }
        }
        let mut err = String::new();
        for e in &self.errors {
            err.push_str(&format!("FAIL  {e}\n"));
        }
        if self.bad() > 0 {
            err.push_str(&format!(
                "FAIL  {} pull_request_target finding(s): each such workflow needs an allow \
                 entry in {} and every job must meet the four guard properties\n",
                self.bad(),
                prt::CONFIG
            ));
        }
        if !self.passed() {
            return (out, err, 1);
        }
        if self.sites.is_empty() {
            out.push_str("no pull_request_target workflow found\n");
        } else {
            out.push_str(&format!(
                "{} pull_request_target workflow(s), each allowed and guarded\n",
                self.sites.len()
            ));
        }
        (out, err, 0)
    }
}

/// Workflow files the script globbed: `*.y*ml` in `.github/workflows`.
pub(crate) fn workflow_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join(".github").join("workflows");
    let mut v: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    n.match_indices(".y")
                        .any(|(i, _)| i + 2 <= n.len().saturating_sub(2))
                        && n.ends_with("ml")
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    v
}

/// Does `needle` occur in any string of `v`, ignoring ASCII case? Runner
/// labels and context names are case-insensitive in GitHub.
fn mentions(v: &Value, needle: &str) -> bool {
    let needle = needle.to_ascii_lowercase();
    mentions_lc(v, &needle)
}

fn mentions_lc(v: &Value, needle: &str) -> bool {
    match v {
        Value::String(s) => s.to_ascii_lowercase().contains(needle),
        Value::Sequence(s) => s.iter().any(|x| mentions_lc(x, needle)),
        Value::Mapping(m) => m
            .iter()
            .any(|(k, x)| mentions_lc(k, needle) || mentions_lc(x, needle)),
        Value::Tagged(t) => mentions_lc(&t.value, needle),
        _ => false,
    }
}

/// One `runs-on` key: its value, the sibling `strategy.matrix` if any, and,
/// for a key inside a `strategy.matrix`, the job's own `runs-on` (`None`
/// when the job has none, e.g. a reusable-workflow `uses:` job).
type Found<'a> = (&'a Value, Option<&'a Value>, Option<Option<&'a Value>>);

/// `runs-on` keys in document order (every one, so the CST pairing holds).
/// `outer` is the `runs-on` of the mapping holding the current one (the job,
/// when the current mapping is its `strategy`); `job` is set inside a
/// `strategy.matrix` to that job's `runs-on`.
fn collect<'a>(
    v: &'a Value,
    parent: Option<&str>,
    outer: Option<&'a Value>,
    job: Option<Option<&'a Value>>,
    out: &mut Vec<Found<'a>>,
) {
    match v {
        Value::Mapping(m) => {
            let matrix = m.get("strategy").and_then(|s| s.get("matrix"));
            let own = m.get("runs-on");
            for (k, x) in m.iter() {
                let key = k.as_str();
                if key == Some("runs-on") {
                    out.push((x, matrix, job));
                }
                let child_job = match job {
                    Some(j) => Some(j),
                    None if parent == Some("strategy") && key == Some("matrix") => Some(outer),
                    None => None,
                };
                collect(x, key, own, child_job, out);
            }
        }
        Value::Sequence(s) => s.iter().for_each(|x| collect(x, None, None, job, out)),
        Value::Tagged(t) => collect(&t.value, parent, outer, job, out),
        _ => {}
    }
}

/// Does this job-level `runs-on` read `matrix.<key>` in a `${{ }}`
/// expression? One that does not parse reads nothing, so the matrix key
/// stays a site of its own (fail closed).
fn reads_matrix_key(on: &Value, key: &str) -> bool {
    let reads = |s: &str| match template(s) {
        Ok(Template::Expr(e)) => parse(&e).is_ok_and(|e| {
            let mut keys = Vec::new();
            matrix_keys(&e, &mut keys);
            keys.iter().any(|k| k.eq_ignore_ascii_case(key))
        }),
        _ => false,
    };
    match on {
        Value::String(s) => reads(s),
        Value::Sequence(items) => items.iter().any(|i| i.as_str().is_some_and(reads)),
        _ => false,
    }
}

/// Can this `runs-on` select a self-hosted runner? Substring test, like the
/// script, but over the whole value (list items, label maps) and, for a
/// `${{ matrix.x }}` selector, over the sibling matrix.
fn selects_self_hosted(on: &Value, matrix: Option<&Value>) -> bool {
    if mentions(on, "self-hosted") {
        return true;
    }
    mentions(on, "matrix") && matrix.is_some_and(|m| mentions(m, "self-hosted"))
}

/// Keys named `runs-on` in the CST, in document order, with their line.
fn cst_sites(src: &str) -> Vec<usize> {
    let (green, _) = cst_parse(src);
    let root = SyntaxNode::new_root(green);
    let mut out = Vec::new();
    for node in root.descendants() {
        if node.kind() != SyntaxKind::MappingEntry {
            continue;
        }
        let Some(key) = node.children().find(|c| c.kind() == SyntaxKind::Key) else {
            continue;
        };
        let k = key.text().to_string();
        if k.trim().trim_matches(|c| c == '"' || c == '\'') != "runs-on" {
            continue;
        }
        let off: usize = key.text_range().start().into();
        out.push(src[..off.min(src.len())].matches('\n').count() + 1);
    }
    out
}

fn to_v(v: &Value) -> V {
    match v {
        Value::Null => V::Null,
        Value::Bool(b) => V::Bool(*b),
        Value::String(s) => V::Str(s.clone()),
        Value::Sequence(s) => V::Arr(s.iter().map(to_v).collect()),
        Value::Number(n) => expr::num(&n.to_string()),
        _ => V::Unknown,
    }
}

/// The values one matrix entry can take for a fork PR. A string holding
/// `${{ }}` is evaluated as GitHub does when it expands the matrix
/// (kapsel#151): a whole expression gives every value it can reach (the
/// `matrix` context does not exist there, so a `matrix.*` in it is unknown);
/// text around an expression, or an expression that does not parse, is
/// unknown, as is a list holding an expression. An unknown can select any
/// runner, so it fails the guard (fail closed).
fn entry_values(v: &Value) -> Vec<V> {
    match v {
        Value::String(s) if s.contains("${{") => match template(s) {
            Ok(Template::Expr(e)) => match parse(&e) {
                Ok(e) => eval(&e, &HashMap::new()),
                Err(_) => vec![V::Unknown],
            },
            _ => vec![V::Unknown],
        },
        _ if mentions(v, "${{") => vec![V::Unknown],
        _ => vec![to_v(v)],
    }
}

/// Every value `matrix.<key>` can take: the listed values plus `include`s.
fn matrix_values(matrix: Option<&Value>, key: &str) -> Option<Vec<V>> {
    let m = matrix?.as_mapping()?;
    let mut out = Vec::new();
    for (k, x) in m.iter() {
        match k.as_str() {
            Some("include") => {
                for inc in x.as_sequence()? {
                    for (k2, x2) in inc.as_mapping()?.iter() {
                        if k2.as_str().is_some_and(|n| n.eq_ignore_ascii_case(key)) {
                            out.extend(entry_values(x2));
                        }
                    }
                }
            }
            Some("exclude") => {}
            Some(n) if n.eq_ignore_ascii_case(key) => match x {
                Value::Sequence(s) => out.extend(s.iter().flat_map(entry_values)),
                // a `${{ fromJSON(..) }}` matrix: not enumerable
                _ => return None,
            },
            _ => {}
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Can this `runs-on` land on a non-hosted runner for a fork PR? `Err` carries
/// the reason (fail closed: anything not understood is a failure).
fn judge(on: &Value, matrix: Option<&Value>) -> Result<(), String> {
    let src = match on {
        Value::String(s) => s,
        Value::Sequence(items) => {
            let labels: Vec<V> = items
                .iter()
                .map(|i| match i.as_str() {
                    Some(s) if !s.contains("${{") => V::Str(s.to_string()),
                    _ => V::Unknown,
                })
                .collect();
            return if selects_non_hosted(&V::Arr(labels)) {
                Err("a label list selects self-hosted runners with no guard".into())
            } else {
                Ok(())
            };
        }
        _ => return Err("runs-on is a mapping; its labels cannot be checked".into()),
    };
    let expr = match template(src)? {
        Template::Plain(s) => {
            return if hosted_label(&s) {
                Ok(())
            } else {
                Err(format!(
                    "`{s}` is not a GitHub-hosted label and has no guard"
                ))
            };
        }
        Template::Expr(e) => parse(&e)?,
    };
    let mut keys = Vec::new();
    matrix_keys(&expr, &mut keys);
    let mut domains: Vec<(String, Vec<V>)> = Vec::new();
    for k in keys {
        let vals =
            matrix_values(matrix, &k).ok_or_else(|| format!("matrix.{k} cannot be enumerated"))?;
        domains.push((k, vals));
    }
    let total: usize = domains.iter().map(|(_, v)| v.len()).product();
    if total > 4096 {
        return Err("matrix too large to enumerate".into());
    }
    for n in 0..total {
        let mut rest = n;
        let mut env = HashMap::new();
        let mut desc = Vec::new();
        for (k, vals) in &domains {
            let v = vals[rest % vals.len()].clone();
            rest /= vals.len();
            desc.push(format!("matrix.{k}={v:?}"));
            env.insert(k.clone(), v);
        }
        if eval(&expr, &env).iter().any(selects_non_hosted) {
            return Err(format!(
                "a fork PR can select a non-hosted runner{}{}",
                if desc.is_empty() { "" } else { " when " },
                desc.join(", ")
            ));
        }
    }
    Ok(())
}

/// Scan one workflow file's text. Appends to `rep`.
pub fn fork_guard_file(name: &str, src: &str, rep: &mut Report) {
    let doc: Value = match rivet_yaml::from_str(src) {
        Ok(d) => d,
        Err(e) => {
            rep.errors
                .push(format!("{name}: cannot read as one YAML document: {e}"));
            return;
        }
    };
    // Conservative like the script: any mention of the trigger anywhere in
    // the parsed document counts (comments are not part of the parse).
    let prt = mentions(&doc, "pull_request_target");
    let mut found = Vec::new();
    collect(&doc, None, None, None, &mut found);
    let cst = cst_sites(src);
    if cst.len() != found.len() {
        // Flow mappings, anchored mappings holding a runs-on, anything that
        // breaks the pairing: fail closed rather than guess a line.
        rep.errors.push(format!(
            "{name}: {} runs-on key(s) in the text but {} in the parsed value; cannot pair them",
            cst.len(),
            found.len()
        ));
        return;
    }
    for ((on, matrix, job), line) in found.into_iter().zip(cst) {
        // A `runs-on` key inside a strategy.matrix is a matrix value: it is
        // judged through the job's runs-on only when that runs-on reads
        // `matrix.runs-on`. Otherwise (no job runs-on, e.g. a reusable
        // workflow fed through `with:`, or one that reads other keys) it
        // stays a site of its own.
        let judged_by_job = job.is_some_and(|j| j.is_some_and(|j| reads_matrix_key(j, "runs-on")));
        if judged_by_job || !selects_self_hosted(on, matrix) {
            continue;
        }
        let verdict = if prt {
            Err("the workflow triggers on pull_request_target".to_string())
        } else {
            judge(on, matrix)
        };
        rep.sites.push(Site {
            file: name.to_string(),
            line,
            ok: verdict.is_ok(),
            reason: verdict.err(),
        });
    }
}

/// Rule `fork-guard` over `<root>/.github/workflows`.
pub fn fork_guard(root: &Path) -> Report {
    let mut rep = Report {
        rule: "fork-guard",
        ..Report::default()
    };
    for p in workflow_files(root) {
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("?")
            .to_string();
        match std::fs::read_to_string(&p) {
            Ok(src) => fork_guard_file(&name, &src, &mut rep),
            Err(e) => rep.errors.push(format!("{name}: {e}")),
        }
    }
    rep
}

pub fn run_rule(rule: &str, root: &Path) -> Option<Report> {
    match rule {
        "fork-guard" => Some(fork_guard(root)),
        prt::RULE => Some(prt::pull_request_target(root)),
        _ => None,
    }
}
