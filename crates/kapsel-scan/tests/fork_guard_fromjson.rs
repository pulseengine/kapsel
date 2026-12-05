// rivet: verifies VER-KS-039
//! Rule `fork-guard` with `runs-on: ${{ fromJSON(matrix.<key>) }}` and the
//! guard inside the matrix entry (kapsel#151). The passing reference is a
//! verbatim copy of pulseengine/zwinger's ci.yml (see SOURCE.txt in
//! testdata/kapsel/scan/fork-guard-fromjson); every other case is that file
//! with one stated edit, applied here so the cases cannot drift from it.

use std::path::{Path, PathBuf};
use std::process::Command;

use kapsel_scan::{GUARD_HELP, Report, fork_guard_file};
use sha2::{Digest, Sha256};

/// sha256 of the zwinger file as fetched (SOURCE.txt).
const REFERENCE_SHA256: &str = "13307249b4a8e7ca7ae4c917455cb431b27e9a6887eb4d0d1a678bfb964b51c9";

/// The guarded include value of job `linux` (line 53).
const GUARDED: &str = r##"            runs-on: ${{ (github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository) && '["self-hosted","linux","x64","rust-cpu"]' || '"ubuntu-24.04"' }}
"##;
/// The fork-guard condition inside [`GUARDED`] (also at lines 190, 245, 322).
const COND: &str = "(github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository)";
/// The hosted include value (line 56).
const HOSTED: &str = "            runs-on: '\"ubuntu-24.04-arm\"'\n";

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/kapsel/scan/fork-guard-fromjson")
}

fn reference() -> String {
    std::fs::read_to_string(dir().join("reference/.github/workflows/ci.yml")).unwrap()
}

/// The reference with `old` replaced by `new`; `old` must occur exactly once.
fn edit(old: &str, new: &str) -> String {
    let r = reference();
    assert_eq!(r.matches(old).count(), 1, "edit anchor not unique: {old:?}");
    r.replacen(old, new, 1)
}

fn scan(src: &str) -> Report {
    let mut rep = Report {
        rule: "fork-guard",
        ..Report::default()
    };
    fork_guard_file("ci.yml", src, &mut rep);
    rep
}

/// `(line, ok)` for every site, in order.
fn sites(rep: &Report) -> Vec<(usize, bool)> {
    rep.sites.iter().map(|s| (s.line, s.ok)).collect()
}

/// The other self-hosted jobs of the reference: runs-on guarded in place.
const DIRECT: [usize; 3] = [190, 245, 322];

fn expect(case: &str, src: &str, matrix_line: usize, shift: isize, ok: bool, why: &str) {
    let rep = scan(src);
    assert!(rep.errors.is_empty(), "{case}: {:?}", rep.errors);
    let mut want = vec![(matrix_line, ok)];
    want.extend(
        DIRECT
            .iter()
            .map(|l| ((*l as isize + shift) as usize, true)),
    );
    let got = sites(&rep);
    assert_eq!(got, want, "{case}: {:?}", rep.sites);
    let reason = rep.sites[0].reason.clone().unwrap_or_default();
    assert!(
        reason.contains(why),
        "{case}: reason {reason:?} lacks {why:?}"
    );
    assert_eq!(rep.passed(), ok, "{case}");
    let (_, err, code) = rep.render();
    assert_eq!(code, if ok { 0 } else { 1 }, "{case}");
    assert_eq!(err.contains(GUARD_HELP), !ok, "{case}: help line");
}

#[test]
fn reference_is_the_zwinger_file_verbatim() {
    let h: String = Sha256::digest(reference().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(h, REFERENCE_SHA256);
    assert_eq!(reference().matches(GUARDED).count(), 1);
    assert_eq!(reference().matches(HOSTED).count(), 1);
}

/// Planted pass (fails on the pre-#151 rule): the zwinger shape.
#[test]
fn reference_passes() {
    expect("reference", &reference(), 57, 0, true, "");
}

/// Control: the non-fork branch of the guarded entry is a job output; it is
/// never reached for a fork PR, so it cannot make the guard fail.
#[test]
fn unreachable_output_in_the_non_fork_branch_passes() {
    let src = edit(
        "&& '[\"self-hosted\",\"linux\",\"x64\",\"rust-cpu\"]' ||",
        "&& needs.setup.outputs.self-hosted-labels ||",
    );
    expect("unreachable-output", &src, 57, 0, true, "");
}

/// Planted fail (the issue's): the guard removed from the entry.
#[test]
fn guard_removed_fails() {
    let src = edit(
        GUARDED,
        "            runs-on: '[\"self-hosted\",\"linux\",\"x64\",\"rust-cpu\"]'\n",
    );
    expect("guard-removed", &src, 57, 0, false, "non-hosted runner");
}

/// Planted fail: an entry whose condition is not a fork guard.
#[test]
fn owner_condition_is_not_a_guard() {
    let src = edit(
        GUARDED,
        &GUARDED.replacen(COND, "github.repository_owner == 'pulseengine'", 1),
    );
    expect("owner-condition", &src, 57, 0, false, "non-hosted runner");
}

/// Planted fail: the condition inverted, so a fork PR picks self-hosted.
#[test]
fn inverted_guard_fails() {
    let src = edit(
        GUARDED,
        &GUARDED.replacen(COND, "(github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository)", 1),
    );
    expect("inverted", &src, 57, 0, false, "non-hosted runner");
}

/// Planted fail: the fork branch is a job output, which cannot be evaluated.
#[test]
fn output_in_the_fork_branch_fails() {
    let src = edit(
        "|| '\"ubuntu-24.04\"' }}",
        "|| needs.setup.outputs.runner }}",
    );
    expect(
        "output-fork-branch",
        &src,
        57,
        0,
        false,
        "non-hosted runner",
    );
}

/// Planted fail: an entry that is an output passed to fromJSON.
#[test]
fn output_entry_fails() {
    let src = edit(
        HOSTED,
        "            runs-on: ${{ needs.setup.outputs.runs-on }}\n",
    );
    expect("output-entry", &src, 57, 0, false, "non-hosted runner");
}

/// Planted fail (fails open on the pre-#151 rule): text around an expression
/// in an entry is not evaluated as a literal.
#[test]
fn text_around_an_expression_in_an_entry_fails() {
    let src = edit(
        HOSTED,
        "            runs-on: '\"ubuntu-${{inputs.arch}}\"'\n",
    );
    expect("mixed-text", &src, 57, 0, false, "non-hosted runner");
}

/// Planted fail: an include entry that adds an unguarded self-hosted runner.
#[test]
fn include_adding_self_hosted_fails() {
    let src = edit(
        HOSTED,
        &format!(
            "{HOSTED}          - name: extra arm64\n            runs-on: '[\"self-hosted\",\"linux\",\"arm64\"]'\n"
        ),
    );
    expect("include-adds", &src, 59, 2, false, "non-hosted runner");
}

/// Stays FAIL: an `include:` that is itself an expression is not enumerated,
/// even a fromJSON of a literal.
#[test]
fn include_as_an_expression_fails() {
    let r = reference();
    let start = r.find("        include:\n").unwrap();
    let end = r.find(HOSTED).unwrap() + HOSTED.len();
    let src = format!(
        "{}        include: ${{{{ fromJSON('[{{\"name\":\"self-hosted x64\",\"runs-on\":\"\\\"ubuntu-24.04\\\"\"}}]') }}}}\n{}",
        &r[..start],
        &r[end..]
    );
    expect(
        "include-expression",
        &src,
        50,
        -7,
        false,
        "cannot be enumerated",
    );
}

/// The job-level runs-on of job `linux` (line 57).
const JOB_RUNS_ON: &str = "    runs-on: ${{ fromJSON(matrix.runs-on) }}\n";

/// Planted (passed on the first #151 patch): a reusable-workflow job has no
/// runs-on to judge the matrix value through, so the matrix runs-on key is a
/// site of its own and fails.
#[test]
fn reusable_workflow_job_keeps_the_matrix_runs_on_a_site() {
    let src = edit(
        JOB_RUNS_ON,
        "    uses: ./.github/workflows/linux.yml\n    with:\n      runner: ${{ matrix.runs-on }}\n",
    );
    expect("uses-job", &src, 53, 2, false, "non-hosted runner");
    let r = scan(
        "on: pull_request\njobs:\n  call:\n    strategy:\n      matrix:\n        runs-on: [self-hosted]\n    \
         uses: ./.github/workflows/build.yml\n    with:\n      runner: ${{ matrix.runs-on }}\n",
    );
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(sites(&r), vec![(6, false)], "{:?}", r.sites);
}

/// Planted: a job runs-on that does not read `matrix.runs-on` does not judge
/// the matrix value, so the matrix runs-on key stays a site and fails.
#[test]
fn job_runs_on_not_reading_the_key_keeps_it_a_site() {
    let src = edit(JOB_RUNS_ON, "    runs-on: ubuntu-24.04\n");
    expect("not-read", &src, 53, 0, false, "non-hosted runner");
}

/// The CLI on the committed reference passes and names every site.
#[test]
fn cli_passes_on_the_reference() {
    let o = Command::new(env!("CARGO_BIN_EXE_kapsel-scan"))
        .args(["--rule", "fork-guard", "--root"])
        .arg(dir().join("reference"))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let out = String::from_utf8_lossy(&o.stdout);
    for l in [57, 190, 245, 322] {
        assert!(out.contains(&format!("ok    ci.yml:{l}\n")), "{out}");
    }
}
