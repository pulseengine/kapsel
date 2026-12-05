//! The `kapsel.check-web.v1` result for each outcome (REQ-KS-067).
//! `scripts/check-web-smoke.mjs` asserts the same cases on the transpiled
//! bundle.

use super::*;

const PROFILE: &str = r#"{"schema":"zwinger.grants.v1","read":["/usr"],"write":["/w"],
    "deny_read":["/w/.env"],"deny_write":[],"noexec":[],"exec":[]}"#;

fn run(command: &str, grants: Option<&str>) -> Value {
    let text = check(command, grants);
    let v: Value = serde_json::from_str(&text).expect("the result is JSON");
    assert_eq!(v["schema"], SCHEMA, "{text}");
    v
}

fn keys(v: &Value) -> Vec<&str> {
    let mut k: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    k.sort();
    k
}

#[test]
fn a_planned_command_carries_the_plan_the_cli_prints() {
    let v = run("echo hi > out.txt", None);
    assert_eq!(v["outcome"], "plan");
    assert_eq!(
        keys(&v),
        [
            "diagnostics",
            "findings",
            "grants",
            "outcome",
            "plan",
            "schema"
        ]
    );
    assert_eq!(v["plan"], plan_json("echo hi > out.txt").unwrap());
    assert_eq!(v["plan"]["outcome"], "plan");
    assert_eq!(v["plan"]["schema"], kapsel_plan::PLAN_SCHEMA);
    assert_eq!(v["plan"]["grants"]["write"][0], "out.txt");
    assert_eq!(v["plan"]["diagnostics"]["schema"], kapsel_diag::DIAG_SCHEMA);
    assert_eq!(v["plan"]["diagnostics"]["file"], "-c");
    assert_eq!(v["findings"], json!([]));
    assert_eq!(v["diagnostics"], "");
    assert_eq!(v["grants"]["source"], "standalone");
    assert_eq!(v["grants"]["write"], json!(["."]));
}

#[test]
fn a_refused_command_carries_its_finding_and_rendered_diagnostic() {
    let v = run("cat x || true", None);
    assert_eq!(v["outcome"], "refused");
    assert_eq!(v["plan"]["outcome"], "refused");
    let f = &v["findings"][0];
    assert_eq!(f["rule"], "KS-R001");
    assert_eq!(f["severity"], "refuse");
    assert_eq!((f["line"].as_u64(), f["col"].as_u64()), (Some(1), Some(7)));
    assert!(f["message"].as_str().is_some_and(|m| !m.is_empty()));
    assert!(f["help"].is_string(), "{f}");
    let d = v["diagnostics"].as_str().unwrap();
    assert!(d.starts_with("error[KS-R001]: "), "{d}");
    assert!(d.contains("--> -c:1:7"), "{d}");
    assert!(d.contains("error: refused: 1 error"), "{d}");
    assert!(!d.contains('\x1b'), "no ANSI colour: {d:?}");
}

#[test]
fn a_parse_error_is_a_ks_r000_refusal() {
    let v = run("echo ok\ngreet() { echo hi; }", None);
    assert_eq!(v["outcome"], "refused");
    let f = &v["findings"][0];
    assert_eq!(f["rule"], "KS-R000");
    assert_eq!(f["line"], 2);
    assert_eq!(f["col"], 1);
    assert!(
        v["diagnostics"]
            .as_str()
            .unwrap()
            .starts_with("error[KS-R000]: ")
    );
}

#[test]
fn a_grants_profile_is_reported_and_leaves_the_plan_alone() {
    let v = run("echo hi > out.txt", Some(PROFILE));
    assert_eq!(v["outcome"], "plan");
    assert_eq!(
        v["grants"],
        json!({"source":"zwinger","read":["/usr"],"write":["/w"],
               "deny_read":["/w/.env"],"deny_write":[],"noexec":[]})
    );
    assert_eq!(v["plan"], run("echo hi > out.txt", None)["plan"]);
}

#[test]
fn an_invalid_profile_is_an_error_with_kapsels_grants_message() {
    let bad = PROFILE.replace(r#""exec":[]"#, r#""exec":["/bin/sh"]"#);
    let v = run("echo hi", Some(&bad));
    assert_eq!(v["outcome"], "error");
    assert_eq!(keys(&v), ["diagnostics", "findings", "outcome", "schema"]);
    assert_eq!(v["findings"], json!([]));
    let want = format!(
        "kapsel: grants: {}\nkapsel: nothing was checked; see `kapsel explain run:grants`\n",
        kapsel_plan::zwinger::parse(&bad).unwrap_err()
    );
    assert_eq!(v["diagnostics"], want);
    assert!(want.contains("v0.5"), "{want}");
    // Every refusal of the shared parser is an error here, an empty profile
    // included (strict mode: no fallback to the standalone grants).
    for p in ["", "{", "[]", r#"{"schema":"zwinger.grants.v2"}"#] {
        assert_eq!(run("echo hi", Some(p))["outcome"], "error", "{p:?}");
    }
}

#[test]
fn a_profile_error_escapes_control_characters() {
    let v = run("echo hi", Some(r#"{"schema":"\u001b[31m"}"#));
    assert_eq!(v["outcome"], "error");
    let d = v["diagnostics"].as_str().unwrap();
    assert!(!d.contains('\u{1b}'), "{d:?}");
    assert!(d.contains("\\x1b[31m"), "{d:?}");
}
