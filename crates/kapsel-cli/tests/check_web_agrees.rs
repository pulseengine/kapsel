//! REQ-KS-067: the browser check bundle (`kapsel-check-web`) gives the plan
//! JSON that `kapsel check --json -c COMMAND` prints, on every committed check
//! input (plant pack, parse goldens, error corpus, dash corpus), and refuses
//! the grants profiles kapsel refuses under zwinger with the same text.
//!
//! This calls the bundle's Rust function natively; scripts/check-web-smoke.mjs
//! runs the transpiled wasm on its own cases.

mod common;

use std::path::Path;

use assert_cmd::Command;
use kapsel_plan::exit;

fn kapsel(dir: &Path) -> Command {
    let mut c = Command::cargo_bin("kapsel").unwrap();
    c.current_dir(dir)
        .env_remove("ZWINGER_PROFILE")
        .env_remove("ZWINGER_GRANTS");
    c
}

#[test]
fn check_web_agrees_with_check_json_on_every_committed_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut inputs = common::check_inputs();
    inputs.extend(common::corpus_scripts());
    let (mut plans, mut refusals) = (0, 0);
    for path in &inputs {
        let text = std::fs::read_to_string(path).unwrap();
        assert!(!text.contains('\0'), "{}: NUL", path.display());
        let out = kapsel(dir.path())
            .args(["check", "--json", "-c", &text])
            .output()
            .unwrap();
        let cli: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{}: CLI stdout is not JSON: {e}", path.display()));
        let web = kapsel_check_web::result(&text, None);
        assert_eq!(web["plan"], cli, "{}: plan JSON differs", path.display());
        // The pretty-printed text is the same too: the CLI prints the object
        // that kapsel_check_web::plan_json returns.
        let pretty = serde_json::to_string_pretty(&kapsel_check_web::plan_json(&text).unwrap())
            .unwrap()
            + "\n";
        assert_eq!(
            pretty,
            String::from_utf8(out.stdout).unwrap(),
            "{}",
            path.display()
        );
        let (outcome, code) = match cli["outcome"].as_str() {
            Some("plan") => {
                plans += 1;
                ("plan", 0)
            }
            Some("refused") => {
                refusals += 1;
                ("refused", exit::REFUSED)
            }
            o => panic!("{}: outcome {o:?}", path.display()),
        };
        assert_eq!(web["outcome"], outcome, "{}", path.display());
        assert_eq!(out.status.code(), Some(code), "{}", path.display());
    }
    // A corpus that lost its plans or its refusals would make this vacuous.
    assert!(
        plans >= 30 && refusals >= 30,
        "{plans} plans, {refusals} refusals"
    );
}

#[test]
fn check_web_refuses_the_profiles_kapsel_refuses_with_the_same_text() {
    let dir = tempfile::tempdir().unwrap();
    for profile in [
        "",
        "{",
        r#"{"schema":"zwinger.grants.v2"}"#,
        r#"{"schema":"zwinger.grants.v1","read":["rel"],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":[]}"#,
        r#"{"schema":"zwinger.grants.v1","read":[],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":["/bin/sh"]}"#,
    ] {
        let out = kapsel(dir.path())
            .env("ZWINGER_GRANTS", profile)
            .args(["check", "--json", "-c", "echo hi"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(exit::GRANTS), "{profile:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        let reason = stderr
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("kapsel: ZWINGER_GRANTS: "))
            .unwrap_or_else(|| panic!("{profile:?}: {stderr}"));
        let web = kapsel_check_web::result("echo hi", Some(profile));
        assert_eq!(web["outcome"], "error", "{profile:?}");
        let first = web["diagnostics"].as_str().unwrap().lines().next().unwrap();
        assert_eq!(first, format!("kapsel: grants: {reason}"), "{profile:?}");
    }
    // Control: a profile kapsel accepts is accepted by both.
    let ok = r#"{"schema":"zwinger.grants.v1","read":["/usr"],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":[]}"#;
    let out = kapsel(dir.path())
        .env("ZWINGER_GRANTS", ok)
        .args(["check", "--json", "-c", "echo hi"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        kapsel_check_web::result("echo hi", Some(ok))["outcome"],
        "plan"
    );
}
