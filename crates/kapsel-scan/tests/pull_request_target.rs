//! Rule `pull-request-target` (REQ-KS-066, kapsel#159) over the fixtures in
//! testdata/kapsel/scan/pull-request-target. The passing reference is a
//! verbatim copy of pulseengine/synth's dependabot-auto-merge.yml (see
//! SOURCE.txt there); each `broken-*` case breaks one guard property of it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use kapsel_scan::prt::{prt_file, pull_request_target};
use kapsel_scan::{Report, run_rule};
use sha2::{Digest, Sha256};

const WF: &str = ".github/workflows/dependabot-auto-merge.yml";
/// sha256 of the synth file as fetched (SOURCE.txt).
const REFERENCE_SHA256: &str = "c0eeb09576bdacdab7b5172c5210d75dc49d983c5f7894e84f2abb38c3e98665";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/kapsel/scan/pull-request-target")
}

fn read(case: &str, file: &str) -> String {
    std::fs::read_to_string(fixtures().join(case).join(file)).unwrap()
}

/// `(case, exit code, the exact stdout site lines)`.
fn table() -> Vec<(&'static str, i32, Vec<&'static str>)> {
    vec![
        ("reference", 0, vec!["ok    dependabot-auto-merge.yml:68"]),
        (
            "reference-no-allow",
            1,
            vec![
                "FAIL  dependabot-auto-merge.yml:68  triggers on pull_request_target with no allow entry in .github/kapsel-scan.toml",
            ],
        ),
        (
            "broken-actor",
            1,
            vec![
                "FAIL  dependabot-auto-merge.yml:74  job `auto-merge`: guard 1 (actor): the job `if:` does not restrict the actor (e.g. github.actor == 'dependabot[bot]')",
            ],
        ),
        (
            "broken-checkout",
            1,
            vec![
                "FAIL  dependabot-auto-merge.yml:82  job `auto-merge`: guard 2 (checkout): `ref:` names the pull request head (`${{ github.event.pull_request.head.sha }}`)",
            ],
        ),
        (
            "broken-run",
            1,
            vec![
                "FAIL  dependabot-auto-merge.yml:101  job `auto-merge`: guard 3 (run): a `${{ }}` expression in a run: block; pass it through env:",
            ],
        ),
        (
            "broken-secrets",
            1,
            vec![
                "FAIL  dependabot-auto-merge.yml:104  job `auto-merge`: guard 4 (secrets): uses `secrets.AUTOMERGE_PAT`; only secrets.GITHUB_TOKEN is allowed",
            ],
        ),
        ("comment-only", 0, vec![]),
        ("no-workflows", 0, vec![]),
        (
            "on-scalar",
            1,
            vec![
                "FAIL  label.yml:2  triggers on pull_request_target with no allow entry in .github/kapsel-scan.toml",
            ],
        ),
        (
            "on-list",
            1,
            vec![
                "FAIL  label.yml:2  triggers on pull_request_target with no allow entry in .github/kapsel-scan.toml",
            ],
        ),
        (
            "on-map",
            1,
            vec![
                "FAIL  label.yml:5  triggers on pull_request_target with no allow entry in .github/kapsel-scan.toml",
            ],
        ),
        (
            "stale-allow",
            1,
            vec![
                "FAIL  .github/kapsel-scan.toml:3  stale allow entry: `gone.yml` is not a workflow in .github/workflows/ that triggers on pull_request_target",
                "FAIL  .github/kapsel-scan.toml:7  stale allow entry: `ci.yml` is not a workflow in .github/workflows/ that triggers on pull_request_target",
            ],
        ),
    ]
}

fn sites(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|l| l.starts_with("ok    ") || l.starts_with("FAIL  "))
        .collect()
}

#[test]
fn every_fixture_is_classified() {
    let on_disk: BTreeSet<String> = std::fs::read_dir(fixtures())
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_dir())
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    let listed: BTreeSet<String> = table().iter().map(|(c, ..)| c.to_string()).collect();
    assert_eq!(on_disk, listed);
}

#[test]
fn each_case_reports_exactly_its_sites_and_exit_code() {
    for (case, code, want) in table() {
        let (out, err, c) = pull_request_target(&fixtures().join(case)).render();
        assert_eq!(c, code, "{case}: {out}{err}");
        assert_eq!(sites(&out), want, "{case}: {out}{err}");
        if code == 0 {
            assert!(err.is_empty(), "{case}: {err}");
        } else {
            assert!(
                err.contains("pull_request_target finding(s)"),
                "{case}: {err}"
            );
        }
    }
}

#[test]
fn reference_is_the_synth_file_verbatim() {
    let h: String = Sha256::digest(read("reference", WF).as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(h, REFERENCE_SHA256);
}

/// Each broken case is the reference with exactly one stated edit, and the
/// allowed cases share the reference's allow file.
#[test]
fn each_broken_case_is_the_reference_with_one_edit() {
    let r = read("reference", WF);
    let edits = [
        (
            "broken-actor",
            "    if: github.actor == 'dependabot[bot]'\n",
            "    if: github.repository == 'pulseengine/synth'\n",
        ),
        (
            "broken-checkout",
            "# v7.0.1\n",
            "# v7.0.1\n        with:\n          ref: ${{ github.event.pull_request.head.sha }}\n",
        ),
        (
            "broken-run",
            "--squash \"$PR_URL\"\n",
            "--squash \"${{ github.event.pull_request.html_url }}\"\n",
        ),
        (
            "broken-secrets",
            "html_url }}\n          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}\n      # ENFORCED",
            "html_url }}\n          GH_TOKEN: ${{ secrets.AUTOMERGE_PAT }}\n      # ENFORCED",
        ),
    ];
    for (case, from, to) in edits {
        assert_eq!(r.matches(from).count(), 1, "{case}: edit site not unique");
        assert_eq!(read(case, WF), r.replacen(from, to, 1), "{case}");
        assert_eq!(
            read(case, ".github/kapsel-scan.toml"),
            read("reference", ".github/kapsel-scan.toml")
        );
    }
    assert_eq!(read("reference-no-allow", WF), r);
    assert!(
        !fixtures()
            .join("reference-no-allow/.github/kapsel-scan.toml")
            .exists()
    );
}

fn one(src: &str, allowed: bool) -> (Report, bool) {
    let mut rep = Report {
        rule: "pull-request-target",
        ..Report::default()
    };
    let hit = prt_file("w.yml", src, allowed, &mut rep);
    (rep, hit)
}

fn reasons(rep: &Report) -> Vec<(usize, String)> {
    rep.sites
        .iter()
        .filter(|s| !s.ok)
        .map(|s| (s.line, s.reason.clone().unwrap_or_default()))
        .collect()
}

#[test]
fn the_trigger_is_read_from_the_yaml_not_the_text() {
    for (src, hit) in [
        ("on: pull_request_target\njobs: {}\n", true),
        ("\"on\": [pull_request_target]\njobs: {}\n", true),
        ("on:\n  'pull_request_target':\njobs: {}\n", true),
        ("on: push # pull_request_target\njobs: {}\n", false),
        (
            "on: [push]\nenv:\n  X: pull_request_target\njobs: {}\n",
            false,
        ),
        (
            "on: pull_request\nname: pull_request_target\njobs: {}\n",
            false,
        ),
        (
            "on:\n  workflow_dispatch:\n    inputs:\n      pull_request_target: {}\njobs: {}\n",
            false,
        ),
    ] {
        assert_eq!(one(src, false).1, hit, "{src}");
    }
}

#[test]
fn a_job_the_trigger_cannot_reach_is_not_checked() {
    let src = "on: [push, pull_request_target]\njobs:\n  build:\n    if: github.event_name == 'push'\n    runs-on: ubuntu-24.04\n    steps:\n      - run: echo ${{ github.sha }}\n  merge:\n    if: github.actor == 'dependabot[bot]'\n    runs-on: ubuntu-24.04\n    steps:\n      - run: echo ok\n";
    let (rep, _) = one(src, true);
    assert!(rep.passed(), "{:?}", rep.sites);
    // The control: the same build job without the event guard fails 1 and 3.
    let (rep, _) = one(
        &src.replace("github.event_name == 'push'", "always()"),
        true,
    );
    let r = reasons(&rep);
    assert_eq!(r.len(), 2, "{r:?}");
    assert!(r[0].1.contains("guard 1") && r[0].0 == 4, "{r:?}");
    assert!(r[1].1.contains("guard 3") && r[1].0 == 7, "{r:?}");
}

#[test]
fn guard_details_fail_closed() {
    let head = "on: pull_request_target\n";
    // No job-level if: at all: reported at the job key.
    let (rep, _) = one(
        &format!("{head}jobs:\n  a:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: echo\n"),
        true,
    );
    assert_eq!(reasons(&rep)[0].0, 3);
    assert!(reasons(&rep)[0].1.contains("no job-level `if:`"));
    // Text around ${{ }} in if: is always truthy on GitHub.
    let (rep, _) = one(
        &format!(
            "{head}jobs:\n  a:\n    if: ${{{{ github.actor == 'x' }}}} || true\n    steps: []\n"
        ),
        true,
    );
    assert!(reasons(&rep)[0].1.contains("guard 1"), "{:?}", rep.sites);
    // `${{ }}` form of the guard is accepted.
    let (rep, _) = one(
        &format!("{head}jobs:\n  a:\n    if: ${{{{ github.actor == 'x' }}}}\n    steps: []\n"),
        true,
    );
    assert!(rep.passed(), "{:?}", rep.sites);
    // A checkout ref that is not known to be the base fails.
    let (rep, _) = one(
        &format!(
            "{head}jobs:\n  a:\n    if: github.actor == 'x'\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          ref: refs/pull/${{{{ github.event.number }}}}/merge\n"
        ),
        true,
    );
    assert_eq!(reasons(&rep).len(), 1);
    assert!(reasons(&rep)[0].1.contains("guard 2"));
    assert_eq!(reasons(&rep)[0].0, 8);
    // A checkout of a literal ref or the base sha passes.
    let (rep, _) = one(
        &format!(
            "{head}jobs:\n  a:\n    if: github.actor == 'x'\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          ref: ${{{{ github.event.pull_request.base.sha }}}}\n      - uses: actions/checkout@v4\n        with: {{ref: main}}\n"
        ),
        true,
    );
    assert!(rep.passed(), "{:?}", rep.sites);
    // The head repository is the same hazard as the head ref.
    let (rep, _) = one(
        &format!(
            "{head}jobs:\n  a:\n    if: github.actor == 'x'\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          repository: ${{{{ github.event.pull_request.head.repo.full_name }}}}\n"
        ),
        true,
    );
    assert!(
        reasons(&rep)[0]
            .1
            .contains("`repository:` names the pull request head")
    );
    // A ${{ }} inside a multi-line run: block is placed on its own line.
    let (rep, _) = one(
        &format!(
            "{head}jobs:\n  a:\n    if: github.actor == 'x'\n    steps:\n      - run: |\n          echo one\n          echo ${{{{ github.head_ref }}}}\n"
        ),
        true,
    );
    assert_eq!(reasons(&rep)[0].0, 8, "{:?}", rep.sites);
    // A reusable-workflow call cannot be checked here, and inherit passes
    // every secret.
    let (rep, _) = one(
        &format!(
            "{head}jobs:\n  a:\n    if: github.actor == 'x'\n    uses: ./.github/workflows/r.yml\n    secrets: inherit\n"
        ),
        true,
    );
    let r = reasons(&rep);
    assert_eq!(r.len(), 2, "{r:?}");
    assert!(r[0].1.contains("reusable workflow") && r[0].0 == 5, "{r:?}");
    assert!(r[1].1.contains("secrets: inherit") && r[1].0 == 6, "{r:?}");
    // A secret in workflow-level env reaches every job.
    let (rep, _) = one(
        &format!(
            "{head}env:\n  T: ${{{{ secrets.DEPLOY_KEY }}}}\njobs:\n  a:\n    if: github.actor == 'x'\n    steps: []\n"
        ),
        true,
    );
    let r = reasons(&rep);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(
        r[0].1.starts_with("job `(workflow)`: guard 4") && r[0].0 == 3,
        "{r:?}"
    );
    // A secret in a step if: (an expression without ${{ }}).
    let (rep, _) = one(
        &format!(
            "{head}jobs:\n  a:\n    if: github.actor == 'x'\n    steps:\n      - if: secrets.NPM != ''\n        run: echo\n"
        ),
        true,
    );
    assert!(
        reasons(&rep)[0].1.contains("secrets.NPM"),
        "{:?}",
        rep.sites
    );
    // Steps that are not a list, or a step that is not a mapping, cannot
    // be checked: each fails rather than passing unread.
    for (steps, line) in [("steps: oops\n", 5), ("steps:\n      - just text\n", 6)] {
        let (rep, _) = one(
            &format!("{head}jobs:\n  a:\n    if: github.actor == 'x'\n    {steps}"),
            true,
        );
        let r = reasons(&rep);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(
            r[0].1.contains("cannot be checked") && r[0].0 == line,
            "{r:?}"
        );
    }
    // An unreadable file is an error, never a pass.
    let (rep, _) = one("on: [\n", true);
    assert!(!rep.passed());
}

#[test]
fn a_bad_allow_file_fails_the_rule() {
    let dir = std::env::temp_dir().join(format!("kapsel-scan-prt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    std::fs::write(
        dir.join(".github/kapsel-scan.toml"),
        "[[pull-request-target.allow]]\nworkflow = \"a.yml\"\n",
    )
    .unwrap();
    let (out, err, code) = pull_request_target(&dir).render();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(code, 1, "{out}{err}");
    assert_eq!(
        err,
        "FAIL  .github/kapsel-scan.toml:1: allow entry `a.yml` needs a one-line, non-empty `justification`\n"
    );
    assert!(out.is_empty(), "{out}");
}

#[test]
fn cli_runs_the_rule_with_the_same_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_kapsel-scan");
    for (case, code, _) in table() {
        let o = Command::new(bin)
            .args(["--rule", "pull-request-target", "--root"])
            .arg(fixtures().join(case))
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(code), "{case}");
        let (out, _, _) = run_rule("pull-request-target", &fixtures().join(case))
            .unwrap()
            .render();
        assert_eq!(String::from_utf8_lossy(&o.stdout), out, "{case}");
    }
    let o = Command::new(bin)
        .args(["--rule", "pull-request-target", "--json", "--root"])
        .arg(fixtures().join("broken-secrets"))
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v[0]["rule"], "pull-request-target");
    assert_eq!(v[0]["passed"], false);
    assert_eq!(v[0]["sites"][0]["line"], 104);
    // Not a default rule: a pinned caller opts in.
    assert!(!kapsel_scan::DEFAULT_RULES.contains(&"pull-request-target"));
}
