// rivet: verifies VER-KS-037
//! REQ-KS-029: KS-R001 decided by ordeal over the status model.
//!
//! - every refusal carries a checkable certificate: ordeal's trusted checker
//!   re-checks it, and its echo reads back to the query's assertions;
//! - every near miss is sat, with a witness whose leaf outcomes end with a
//!   status other than 0;
//! - planted bugs, one in the model and one in the composition, each turn
//!   a regression case the wrong way (the negative controls);
//! - the query grows linearly with nesting depth.

use super::*;
use crate::decide::{Decision, Verdict, decide};
use crate::model::{PLANT, Plant};
use crate::r001::{FORMS, idle_stage};

/// The right-hand side of the last `||` of `cat missing.txt || RHS`.
fn decide_rhs(rhs: &str) -> (Decision, String) {
    let src = format!("cat missing.txt || {rhs}\n");
    let script = kapsel_syntax::parse(&src).unwrap();
    let item = script.items.last().unwrap();
    let p = item
        .rest
        .iter()
        .rev()
        .find(|(op, _)| *op == ast::AndOrOp::Or)
        .map(|(_, p)| p)
        .unwrap();
    (decide(p, &src), src)
}

fn is_idle_stage(rhs: &str) -> bool {
    let src = format!("cat missing.txt || {rhs}\n");
    let script = kapsel_syntax::parse(&src).unwrap();
    let p = &script.items[0].rest[0].1;
    idle_stage(p, &src).is_some()
}

fn cert_dir() -> std::path::PathBuf {
    let dir = match std::env::var_os("KAPSEL_PROOF_OUT") {
        Some(d) => std::path::PathBuf::from(d).join("ks-r001"),
        None => std::env::temp_dir().join(format!("kapsel-ks-r001-{}", std::process::id())),
    };
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Every example refused for its status has an unsat query whose
/// certificate ordeal's trusted checker accepts, about that query. The
/// certificates and queries are written to `$KAPSEL_PROOF_OUT/ks-r001/`.
#[test]
fn every_refusal_carries_a_certificate_ordeal_rechecks() {
    let dir = cert_dir();
    let mut n = 0;
    for f in FORMS {
        for (i, rhs) in f.refused.iter().enumerate() {
            if is_idle_stage(rhs) {
                continue;
            }
            let (d, _) = decide_rhs(rhs);
            let Verdict::AlwaysZero {
                certificate,
                sha256,
            } = &d.verdict
            else {
                panic!("{} example {rhs:?}: {:?}", f.id, d.verdict);
            };
            assert_eq!(&crate::sha256_hex(certificate), sha256);
            let name = format!("{}-{i}", f.id);
            std::fs::write(dir.join(format!("{name}.smt2")), &d.query).unwrap();
            std::fs::write(dir.join(format!("{name}.cert.json")), certificate).unwrap();
            let back = std::fs::read_to_string(dir.join(format!("{name}.cert.json"))).unwrap();
            let b = ordeal::EchoCertificate::from_cert_v5(&back)
                .unwrap_or_else(|e| panic!("{rhs:?}: {e:?}"));
            b.recheck().unwrap_or_else(|e| panic!("{rhs:?}: {e:?}"));
            let read = |t: &str| match ordeal::smtlib::assertions_at_check_sat(t) {
                Ok((Some(a), _)) => format!("{a:?}"),
                other => panic!("{rhs:?}: ordeal does not read it: {other:?}"),
            };
            assert_eq!(
                read(&b.certificate.echo.text),
                read(&d.query),
                "{rhs:?}: the certificate is about another query"
            );
            n += 1;
        }
    }
    eprintln!("{n} certificates re-checked, written to {}", dir.display());
    assert!(n > 60, "{n}");
}

/// Every near miss is sat, and the witness ends with a status other than 0;
/// for the simplest ones the witness is the one outcome that fails.
#[test]
fn every_near_miss_is_sat_with_a_failing_witness() {
    for f in FORMS {
        for rhs in f.kept {
            let (d, _) = decide_rhs(rhs);
            let Verdict::CanFail {
                status,
                input,
                witness,
                ..
            } = &d.verdict
            else {
                panic!("{} near miss {rhs:?}: {:?}", f.id, d.verdict);
            };
            assert_ne!(*status, 0, "{rhs:?}");
            assert_ne!(*input, 0, "{rhs:?}: the left-hand side failed");
            assert_eq!(witness.len(), d.leaves.len(), "{rhs:?}");
        }
    }
    let (d, _) = decide_rhs("exit 1");
    let Verdict::CanFail {
        status,
        exited,
        witness,
        ..
    } = d.verdict
    else {
        panic!()
    };
    assert_eq!((status, exited), (1, true));
    assert_eq!(witness[0].text, "exit 1");
    assert_eq!((witness[0].status, witness[0].exited), (1, true));
    // A bare `exit` exits with the left-hand side's status.
    let (d, _) = decide_rhs("exit");
    let Verdict::CanFail { status, input, .. } = d.verdict else {
        panic!()
    };
    assert_eq!(status, input);
}

/// A loop that never ends has no outcome: no claim (not a refusal).
#[test]
fn a_right_hand_side_with_no_outcome_is_not_claimed() {
    for rhs in [
        "until false; do true; done",
        "while true; do :; done",
        "while ! [ \"x$V\"; do :; done",
    ] {
        let (d, src) = decide_rhs(rhs);
        assert!(
            matches!(d.verdict, Verdict::NoOutcome),
            "{rhs:?}: {:?}",
            d.verdict
        );
        assert!(!rules(&src).contains(&"KS-R001".to_string()), "{rhs:?}");
    }
    // An exit in its body gives it an outcome.
    let (d, _) = decide_rhs("while true; do exit 0; done");
    assert!(matches!(d.verdict, Verdict::AlwaysZero { .. }));
    let (d, _) = decide_rhs("while true; do exit 1; done");
    assert!(matches!(d.verdict, Verdict::CanFail { .. }));
}

/// The refusal names the leaves' outcomes and the query's hash.
#[test]
fn a_refusal_names_the_model_and_the_query() {
    let out = run("cat missing.txt || ! false\n");
    let f = findings(&out)
        .into_iter()
        .find(|f| f.rule == "KS-R001")
        .unwrap()
        .clone();
    assert!(
        f.message.contains("`false` returns {1} (M02)"),
        "{}",
        f.message
    );
    let (d, _) = decide_rhs("! false");
    let sha = crate::sha256_hex(&d.query);
    assert!(f.notes.iter().any(|n| n.contains(&sha)), "{:?}", f.notes);
}

/// The status of an `$(( ))` that can fault is "exits 2" (M27); one that
/// cannot is not.
#[test]
fn arithmetic_that_can_fault_exits_2() {
    for (rhs, refused) in [
        ("X=$((1 + 2))", true),
        ("X=$((6 / 3))", true),
        ("X=$((1 / 0))", false),
        ("X=$((1 % 0))", false),
        ("X=$((1 << 64))", false),
        ("X=$((V + 1))", false),
        ("X=$((0 && 1 / 0))", true),
        ("true ${U:?}", false),
        ("true ${U:-0}", true),
    ] {
        let (d, _) = decide_rhs(rhs);
        assert_eq!(
            matches!(d.verdict, Verdict::AlwaysZero { .. }),
            refused,
            "{rhs:?}: {:?}",
            d.verdict
        );
    }
}

/// No source text enters the query: a right-hand side holding a newline
/// and SMT-LIB gives the same assertions as one of the same length holding
/// neither, and stays sat (on the first draft of this change the newline
/// ended the query's comment and `(assert false)` made it a refusal).
#[test]
fn source_text_never_enters_the_query() {
    let smt = "{ echo '\n(assert false)\n(check-sat)\n'; cat a; }";
    let plain = "{ echo '\nxxxxxxxxxxxxxx\nxxxxxxxxxxx\n'; cat a; }";
    assert_eq!(smt.len(), plain.len());
    let (a, src) = decide_rhs(smt);
    let (b, _) = decide_rhs(plain);
    let read = |t: &str| match ordeal::smtlib::assertions_at_check_sat(t) {
        Ok((Some(x), _)) => format!("{x:?}"),
        other => panic!("ordeal does not read it: {other:?}"),
    };
    assert_eq!(read(&a.query), read(&b.query));
    assert_eq!(a.query, b.query);
    assert!(!a.query.contains("echo") && !a.query.contains("(assert false)"));
    assert!(
        matches!(a.verdict, Verdict::CanFail { .. }),
        "{:?}",
        a.verdict
    );
    assert!(!rules(&src).contains(&"KS-R001".to_string()));
}

/// KS-R001 fails closed: when ordeal gives no verdict, on the first query
/// or on "some outcome exists", the right-hand side is refused as
/// undecided, with its own message; a proven "no outcome" stays kept.
#[test]
fn no_verdict_from_the_solver_is_a_refusal() {
    for (plant, rhs) in [
        // Kept when decided (it can fail).
        (Plant::SolverError, "cat a"),
        // Refused as always 0 when decided; here the second query errs.
        (Plant::SolverErrorOnOutcome, "exit 0"),
    ] {
        PLANT.set(plant);
        let (d, src) = decide_rhs(rhs);
        let out = run(&src);
        PLANT.set(Plant::None);
        assert!(
            matches!(d.verdict, Verdict::Undecided(_)),
            "{rhs:?}: {:?}",
            d.verdict
        );
        assert!(matches!(out, CheckOutcome::Refused(_)), "{rhs:?}");
        let f = findings(&out)
            .into_iter()
            .find(|f| f.rule == "KS-R001")
            .unwrap_or_else(|| panic!("{rhs:?}: no KS-R001"))
            .clone();
        assert!(
            f.message.starts_with(&format!(
                "kapsel could not decide whether `|| {rhs}` can fail"
            )),
            "{}",
            f.message
        );
        assert!(!f.message.contains("cannot fail"), "{}", f.message);
    }
    // Controls: decided, `cat a` is kept and `exit 0` refused as always 0.
    assert!(!rules("cat missing.txt || cat a\n").contains(&"KS-R001".to_string()));
    let out = run("cat missing.txt || exit 0\n");
    assert!(
        findings(&out)
            .iter()
            .any(|f| f.message.contains("cannot fail"))
    );
    // A proven "no outcome" is not an error: kept.
    let (d, _) = decide_rhs("until false; do true; done");
    assert!(matches!(d.verdict, Verdict::NoOutcome));
}

/// The regression suite's verdicts under a plant: (case, expected refused,
/// actually refused) for each case that comes out the wrong way.
fn suite_mismatches(plant: Plant) -> Vec<(String, bool)> {
    PLANT.set(plant);
    let mut wrong = Vec::new();
    for f in FORMS {
        for (rhs, want) in f
            .refused
            .iter()
            .map(|r| (r, true))
            .chain(f.kept.iter().map(|k| (k, false)))
        {
            let src = format!("cat missing.txt || {rhs}\n");
            let got = rules(&src).contains(&"KS-R001".to_string());
            if got != want {
                wrong.push((rhs.to_string(), got));
            }
        }
    }
    PLANT.set(Plant::None);
    wrong
}

/// Negative control, model bug: `test` with operands the check cannot
/// decide modelled as {0} turns near misses into refusals, and the suite
/// sees it (`test -n "$V"` is F05's near miss).
#[test]
fn a_planted_model_bug_refuses_a_near_miss() {
    assert!(suite_mismatches(Plant::None).is_empty());
    let wrong = suite_mismatches(Plant::TestAlwaysTrue);
    assert!(
        wrong.contains(&("test -n \"$V\"".to_string(), true)),
        "{wrong:?}"
    );
    assert!(wrong.iter().all(|(_, got)| *got), "{wrong:?}");
}

/// Negative control, composition bug: `!` composed as if absent turns the
/// negated examples into plans, and the suite sees it (`! false` is F06's
/// example).
#[test]
fn a_planted_composition_bug_keeps_an_example() {
    let wrong = suite_mismatches(Plant::NegationIgnored);
    assert!(wrong.contains(&("! false".to_string(), false)), "{wrong:?}");
}

/// Negative controls for the three model bugs of the PR #175 review, each
/// planted back and caught by the regression suite:
/// - `"$@"` read as one word refuses F06's near miss `! test x "$@"`;
/// - a trim that cannot fail refuses F01's near miss `true "${V%x}"` and
///   F07's `X=${V#x}`;
/// - `echo -n` / `printf '%s'` / `> /dev/null` able to fail keeps F04's
///   examples.
#[test]
fn the_review_model_bugs_planted_back_are_caught() {
    let wrong = suite_mismatches(Plant::DollarAtOneField);
    assert!(
        wrong.contains(&("! test x \"$@\"".to_string(), true)),
        "{wrong:?}"
    );
    let wrong = suite_mismatches(Plant::TrimCannotFail);
    for rhs in ["true \"${V%x}\"", "X=${V#x}"] {
        assert!(wrong.contains(&(rhs.to_string(), true)), "{wrong:?}");
    }
    let wrong = suite_mismatches(Plant::NothingWrittenCanFail);
    for rhs in [
        "for i in a; do echo -n; exit; done",
        "for i in a; do printf '%s'; exit; done",
        "for i in a; do echo hi > /dev/null; exit; done",
    ] {
        assert!(wrong.contains(&(rhs.to_string(), false)), "{wrong:?}");
    }
}

/// `"$@"` is zero or more words: no `test` with it is decided, so both of
/// the review's cases get past KS-R001 (the host gives no positional
/// parameters, so `test x "$@"` is `test x`; the model does not claim it).
#[test]
fn quoted_dollar_at_is_not_one_word() {
    for rhs in ["! test x \"$@\"", "test x \"$@\"", "! test \"${@}\" = x"] {
        let (d, _) = decide_rhs(rhs);
        assert!(
            matches!(d.verdict, Verdict::CanFail { .. }),
            "{rhs:?}: {:?}",
            d.verdict
        );
    }
}

/// The query is linear in nesting depth: doubling the depth of a nest
/// (loops, conditions, groups) at most a little more than doubles it.
#[test]
fn the_query_grows_linearly_with_nesting_depth() {
    for (open, close) in [
        ("for i in a; do cat a; ", "; done"),
        ("while cat a; do ", "; done"),
        ("until cat a; do ", "; done"),
        ("if cat a; then ", "; fi"),
        ("{ cat a; ", "; }"),
        ("case x in x) cat a; ", ";; esac"),
        ("! { cat a; ", "; }"),
    ] {
        let size = |d: usize| {
            let rhs = format!("{}true{}", open.repeat(d), close.repeat(d));
            decide_rhs(&rhs).0.query.len()
        };
        let (a, b) = (size(12), size(24));
        assert!(
            b < a * 9 / 4,
            "{open:?}: depth 12 {a} bytes, depth 24 {b} bytes"
        );
    }
    // Loops in conditions of loops: the condition holding a loop is
    // encoded once.
    let size = |d: usize| {
        let rhs = format!(
            "{}true{}",
            "while while cat a; do ".repeat(d),
            "; done; do :; done".repeat(d)
        );
        decide_rhs(&rhs).0.query.len()
    };
    let (a, b) = (size(6), size(12));
    assert!(
        b < a * 9 / 4,
        "while-in-condition: depth 6 {a}, depth 12 {b}"
    );
}

fn or_rhs<'a>(items: &'a [ast::AndOrList], out: &mut Vec<&'a ast::Pipeline>) {
    for i in items {
        for (op, p) in &i.rest {
            if *op == ast::AndOrOp::Or {
                out.push(p);
            }
        }
        for p in std::iter::once(&i.first).chain(i.rest.iter().map(|(_, p)| p)) {
            for c in &p.commands {
                match c {
                    ast::Command::Simple(_) => {}
                    ast::Command::For(f) => or_rhs(&f.body, out),
                    ast::Command::While(w) => {
                        or_rhs(&w.condition, out);
                        or_rhs(&w.body, out);
                    }
                    ast::Command::If(x) => x.lists().into_iter().for_each(|l| or_rhs(l, out)),
                    ast::Command::Brace(g) => or_rhs(&g.body, out),
                    ast::Command::Case(k) => k.clauses.iter().for_each(|c| or_rhs(&c.body, out)),
                }
            }
        }
    }
}

/// Check time on the corpus (every `.sh` under `testdata/kapsel`, and every
/// file under `$KAPSEL_R001_SAMPLES` if set), and the share of it spent in
/// KS-R001's decision. Run with `cargo test -p kapsel-check measure_check_time
/// -- --ignored --nocapture`.
#[test]
#[ignore]
fn measure_check_time() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/kapsel");
    let mut files = Vec::new();
    let mut stack = vec![root];
    if let Some(d) = std::env::var_os("KAPSEL_R001_SAMPLES") {
        stack.push(d.into());
    }
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "sh") {
                files.push(p);
            }
        }
    }
    let (mut parsed, mut rhs_n, mut refused) = (0, 0, 0);
    let (mut check_t, mut decide_t) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
    let mut slowest = (std::time::Duration::ZERO, String::new());
    for f in &files {
        let Ok(src) = std::fs::read_to_string(f) else {
            continue;
        };
        let Ok(script) = kapsel_syntax::parse(&src) else {
            continue;
        };
        parsed += 1;
        let t = std::time::Instant::now();
        let _ = check(&src, &script);
        check_t += t.elapsed();
        let mut rhs = Vec::new();
        or_rhs(&script.items, &mut rhs);
        for p in rhs {
            let t = std::time::Instant::now();
            let d = decide(p, &src);
            let took = t.elapsed();
            decide_t += took;
            rhs_n += 1;
            refused += matches!(d.verdict, Verdict::AlwaysZero { .. }) as usize;
            if took > slowest.0 {
                slowest = (took, f.display().to_string());
            }
        }
    }
    eprintln!(
        "MEASURE {} files, {parsed} parsed: check {check_t:?} in total ({:?} per file); \
         {rhs_n} right-hand sides of `||` ({refused} always 0): decide {decide_t:?} \
         ({:?} each, slowest {:?} in {})",
        files.len(),
        check_t / parsed.max(1) as u32,
        decide_t / rhs_n.max(1) as u32,
        slowest.0,
        slowest.1
    );
}
