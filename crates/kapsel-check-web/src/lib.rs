//! kapsel's check stage for the browser playground (REQ-KS-067, kapsel#185).
//!
//! [`check`] parses and checks one command and returns JSON with schema
//! `kapsel.check-web.v1`. Built for `wasm32-wasip2`, the crate is a
//! component of world `check-web` (`wit/kapsel-check-web.wit`) that exports
//! the same function; jco transpiles it into the ES module of
//! `kapsel-check-web.tar.gz` (docs/check-web.md).
//!
//! The call runs nothing and touches no file: it is parse -> check ->
//! render, all pure functions of the two strings. There is no compiler, no
//! host and no salsa database in this crate.
//!
//! The stages are those of `kapsel check --json -c COMMAND`
//! (`kapsel_db::check`): `kapsel_syntax::parse`, then `kapsel_check::check`
//! or, on a parse error, `kapsel_check::refuse_parse_errors`, merged with
//! the similar-command findings of `kapsel_analysis` by
//! `kapsel_analysis::merge`. kapsel-cli's `check_web_agrees` test holds the
//! `plan` field equal to the CLI's output on every committed check input.

use kapsel_diag::{Options, Source};
use kapsel_plan::{CheckOutcome, Finding};
use serde_json::{Value, json};

/// Schema id of [`check`]'s result.
pub const SCHEMA: &str = "kapsel.check-web.v1";

/// The command that panics in a component built with feature `test-trap`.
/// In any other build it is checked like every other command.
pub const TRAP_COMMAND: &str = "kapsel-check-web-test-trap";

/// The source name in diagnostics, as `kapsel check -c COMMAND` names it.
pub const SOURCE_NAME: &str = "-c";

/// The full check of `text`, as `kapsel_db::check` computes it.
pub fn outcome(text: &str) -> CheckOutcome {
    match kapsel_syntax::parse(text) {
        Ok(script) => {
            let checked = kapsel_check::check(text, &script);
            let shapes = kapsel_analysis::shapes(text, &script);
            kapsel_analysis::merge(checked, &kapsel_analysis::analyze_shapes(text, &shapes))
        }
        Err(errors) => {
            let refused = kapsel_check::refuse_parse_errors(text, &errors);
            kapsel_analysis::merge(refused, &kapsel_analysis::analyze_shapes(text, &[]))
        }
    }
}

/// The object `kapsel check --json -c COMMAND` prints for `command`.
pub fn plan_json(command: &str) -> Result<Value, String> {
    kapsel_diag::check_json(Source::new(SOURCE_NAME, command), &outcome(command))
}

/// Checks `command` under `grants` (a `zwinger.grants.v1` profile, or None
/// for the standalone grants) and returns the `kapsel.check-web.v1` JSON.
pub fn check(command: &str, grants: Option<&str>) -> String {
    result(command, grants).to_string()
}

/// [`check`]'s result as a JSON value.
pub fn result(command: &str, grants: Option<&str>) -> Value {
    // The profile is read first, as kapsel reads ZWINGER_GRANTS before the
    // source: a profile that cannot be read stops the call before the
    // command is parsed.
    let grants = match grants {
        None => standalone_grants(),
        Some(text) => match kapsel_plan::zwinger::parse(text) {
            Ok(g) => profile_grants(&g),
            Err(e) => return error(&e),
        },
    };
    let src = Source::new(SOURCE_NAME, command);
    let outcome = outcome(command);
    let plan = match kapsel_diag::check_json(src, &outcome) {
        Ok(v) => v,
        Err(e) => {
            return json!({
                "schema": SCHEMA,
                "outcome": "error",
                "findings": [],
                "diagnostics": format!("kapsel: internal: cannot serialize the outcome: {e}\n"),
            });
        }
    };
    let kind = match outcome {
        CheckOutcome::Plan(_) => "plan",
        CheckOutcome::Refused(_) => "refused",
    };
    json!({
        "schema": SCHEMA,
        "outcome": kind,
        "plan": plan,
        "grants": grants,
        "findings": findings(command, kapsel_diag::outcome_findings(&outcome)),
        "diagnostics": kapsel_diag::render_outcome(src, &outcome, Options { color: false }),
    })
}

/// An unreadable grants profile: kapsel's exit-78 message, nothing checked.
fn error(e: &str) -> Value {
    json!({
        "schema": SCHEMA,
        "outcome": "error",
        "findings": [],
        "diagnostics": format!(
            "kapsel: grants: {}\nkapsel: nothing was checked; see `kapsel explain run:grants`\n",
            kapsel_diag::escape_controls(e)
        ),
    })
}

/// The standalone grants: the current directory, read and write.
fn standalone_grants() -> Value {
    json!({
        "source": "standalone",
        "read": ["."],
        "write": ["."],
        "deny_read": [],
        "deny_write": [],
        "noexec": [],
    })
}

/// The grants of a parsed `zwinger.grants.v1` profile.
fn profile_grants(g: &kapsel_plan::zwinger::ZwGrants) -> Value {
    let paths = |v: &[std::path::PathBuf]| -> Vec<String> {
        v.iter().map(|p| p.to_string_lossy().into_owned()).collect()
    };
    json!({
        "source": "zwinger",
        "read": paths(&g.read),
        "write": paths(&g.write),
        "deny_read": paths(&g.deny_read),
        "deny_write": paths(&g.deny_write),
        "noexec": paths(&g.noexec),
    })
}

/// The findings in span order (the order the diagnostics render them), each
/// with its 1-based line and column (in characters) of the span start.
fn findings(text: &str, findings: &[Finding]) -> Vec<Value> {
    let mut sorted: Vec<&Finding> = findings.iter().collect();
    sorted.sort_by_key(|f| (f.span.start, f.span.end, f.rule.clone()));
    sorted
        .into_iter()
        .map(|f| {
            let at = kapsel_diag::line_col(text, f.span.start);
            let mut v = json!({
                "rule": f.rule,
                "severity": f.severity,
                "message": f.message,
                "line": at.line,
                "col": at.col,
            });
            if let (Some(h), Some(o)) = (&f.help, v.as_object_mut()) {
                o.insert("help".into(), Value::String(h.clone()));
            }
            v
        })
        .collect()
}

#[cfg(target_arch = "wasm32")]
mod component {
    wit_bindgen::generate!({
        path: "../../wit/kapsel-check-web.wit",
        world: "check-web",
    });

    struct CheckWeb;

    impl Guest for CheckWeb {
        fn check(command: String, grants: Option<String>) -> String {
            // Test builds only (feature `test-trap`, never in the release
            // bundle): a planted panic, so the smoke test can show what a
            // trap leaves behind (docs/check-web.md, "After a trap").
            #[cfg(feature = "test-trap")]
            if command == super::TRAP_COMMAND {
                panic!("planted trap (feature test-trap)");
            }
            super::check(&command, grants.as_deref())
        }
    }

    export!(CheckWeb);
}

#[cfg(test)]
mod tests;
