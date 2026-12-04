//! Fail-closed behaviour of the expression evaluator, on inline workflows.

use kapsel_scan::{Report, fork_guard_file};

fn scan(runs_on: &str) -> Report {
    let src = format!("on: pull_request\njobs:\n  a:\n    runs-on: {runs_on}\n    steps: []\n");
    let mut rep = Report::default();
    fork_guard_file("w.yml", &src, &mut rep);
    rep
}

const GD: &str = "(github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository)";

#[test]
fn correct_guard_passes() {
    let r = scan(&format!(
        "${{{{ {GD} && fromJSON('[\"self-hosted\"]') || 'macos-latest' }}}}"
    ));
    assert_eq!(r.sites.len(), 1);
    assert!(r.sites[0].ok, "{:?}", r.sites[0].reason);
}

#[test]
fn unsupported_syntax_fails_closed() {
    for e in [
        "${{ github.run_number > 3 && 'ubuntu-24.04' || 'self-hosted' }}",
        "${{ format('{0}', 'self-hosted') }}",
        "${{ 'x' }}-self-hosted",
        "${{ matrix['runner'] }} self-hosted",
        "${{ ( 'self-hosted' }}",
    ] {
        let r = scan(&format!("\"{}\"", e.replace('"', "\\\"")));
        assert!(!r.sites.is_empty() && !r.sites[0].ok, "{e}");
    }
}

#[test]
fn guard_with_hosted_fallback_only_is_not_enough_if_selected_by_unknown() {
    let r = scan("${{ inputs.fast && 'self-hosted' || 'ubuntu-24.04' }}");
    assert!(!r.sites[0].ok);
}

#[test]
fn hosted_labels() {
    use kapsel_scan::expr::hosted_label;
    for l in [
        "ubuntu-24.04",
        "ubuntu-latest",
        "macos-14",
        "windows-latest",
    ] {
        assert!(hosted_label(l), "{l}");
    }
    for l in [
        "self-hosted",
        "linux",
        "ubuntu-self-hosted",
        "my runner",
        "",
    ] {
        assert!(!hosted_label(l), "{l}");
    }
}

fn scan_src(src: &str) -> Report {
    let mut rep = Report::default();
    fork_guard_file("w.yml", src, &mut rep);
    rep
}

/// `(line, ok)` for every site.
fn sites(r: &Report) -> Vec<(usize, bool)> {
    r.sites.iter().map(|s| (s.line, s.ok)).collect()
}

/// A job whose runs-on reads `matrix.n`, with `n` taking `vals`.
fn matrix_n(runs_on: &str, vals: &str) -> Report {
    scan_src(&format!(
        "on: pull_request\njobs:\n  a:\n    strategy:\n      matrix:\n        n: {vals}\n        \
         note: [self-hosted]\n    runs-on: {runs_on}\n    steps: []\n"
    ))
}

/// Planted (passed before: a label in other case was not a site).
#[test]
fn self_hosted_in_any_case_is_a_site() {
    let r = scan_src(&format!(
        "on: pull_request\njobs:\n  a:\n    runs-on: ${{{{ {GD} && fromJSON('[\"self-hosted\"]') || 'ubuntu-24.04' }}}}\n    \
         steps: []\n  b:\n    runs-on: [Self-Hosted, linux]\n    steps: []\n"
    ));
    assert_eq!(sites(&r), vec![(4, true), (7, false)], "{:?}", r.sites);
}

/// Planted (passed before: `Matrix.os` was not read as the matrix context).
#[test]
fn matrix_context_in_any_case_is_a_site() {
    let r = scan_src(&format!(
        "on: pull_request\njobs:\n  a:\n    runs-on: ${{{{ {GD} && fromJSON('[\"self-hosted\"]') || 'ubuntu-24.04' }}}}\n    \
         steps: []\n  b:\n    strategy:\n      matrix:\n        os: [ubuntu-24.04, self-hosted]\n    \
         runs-on: ${{{{ Matrix.os }}}}\n    steps: []\n"
    ));
    assert_eq!(sites(&r), vec![(4, true), (10, false)], "{:?}", r.sites);
}

/// Control: the guard and the label in other case still pass.
#[test]
fn guard_in_other_case_passes() {
    let r = scan(
        "${{ (GitHub.Event_Name != 'pull_request' || GitHub.Event.Pull_Request.Head.Repo.Full_Name == \
         GitHub.Repository) && fromJSON('[\"Self-Hosted\"]') || 'ubuntu-24.04' }}",
    );
    assert_eq!(sites(&r), vec![(4, true)], "{:?}", r.sites);
}

/// Planted (passed before: the number 0 was the string "0", truthy).
#[test]
fn zero_is_falsy() {
    for z in ["[0]", "[-0]", "[0.0]"] {
        let r = matrix_n("${{ !matrix.n && 'self-hosted' || 'ubuntu-24.04' }}", z);
        assert_eq!(sites(&r), vec![(8, false)], "{z}: {:?}", r.sites);
    }
    let r = scan("${{ !0 && 'self-hosted' || 'ubuntu-24.04' }}");
    assert_eq!(sites(&r), vec![(4, false)], "{:?}", r.sites);
}

/// Planted (passed before): a number compared with a string is not modelled,
/// so it may be true or false.
#[test]
fn number_against_string_is_unknown() {
    let r = matrix_n(
        "${{ matrix.n == '0' && 'ubuntu-24.04' || 'self-hosted' }}",
        "[0]",
    );
    assert_eq!(sites(&r), vec![(8, false)], "{:?}", r.sites);
}

/// Control: a non-zero number is truthy, and numbers compare as numbers.
#[test]
fn nonzero_is_truthy_and_numbers_compare() {
    let r = matrix_n(
        "${{ !matrix.n && 'self-hosted' || 'ubuntu-24.04' }}",
        "[1, 2.5]",
    );
    assert_eq!(sites(&r), vec![(8, true)], "{:?}", r.sites);
    let r = matrix_n(
        "${{ matrix.n == 1 && 'ubuntu-24.04' || 'self-hosted' }}",
        "[1, 1.0]",
    );
    assert_eq!(sites(&r), vec![(8, true)], "{:?}", r.sites);
    let r = scan("${{ !1 && 'self-hosted' || 'ubuntu-24.04' }}");
    assert_eq!(sites(&r), vec![(4, true)], "{:?}", r.sites);
}
