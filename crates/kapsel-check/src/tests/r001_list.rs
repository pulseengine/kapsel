//! KS-R001's regression suite (`crate::r001::FORMS`, the v0.3.0 list; the
//! decision is ordeal's over the status model since REQ-KS-029): every
//! example is refused, every near miss gets a plan, every right-hand side the
//! reviews found is on the list, `docs/first-shell.md` carries the same
//! tables, and the check is linear in nesting depth.

use super::*;
use crate::r001::{DOC_BEGIN, DOC_END, FORMS, MODEL_BEGIN, MODEL_END, markdown_table, model_table};

fn r001_refused(rhs: &str) -> bool {
    has(
        &format!("cat missing.txt || {rhs}\n"),
        "KS-R001",
        Severity::Refuse,
    )
}

#[test]
fn every_example_is_refused_and_every_near_miss_gets_past_ks_r001() {
    let mut ids = std::collections::BTreeSet::new();
    for f in FORMS {
        assert!(ids.insert(f.id), "{}: duplicate id", f.id);
        assert!(!f.refused.is_empty(), "{}: no example", f.id);
        assert!(!f.kept.is_empty(), "{}: no near miss", f.id);
        for rhs in f.refused {
            assert!(
                r001_refused(rhs),
                "{} example {rhs:?}: {:?}",
                f.id,
                rules(rhs)
            );
        }
        for rhs in f.kept {
            let src = format!("cat missing.txt || {rhs}\n");
            assert!(
                !rules(&src).contains(&"KS-R001".to_string()),
                "{} near miss {rhs:?} is refused: {:?}",
                f.id,
                findings(&run(&src))
                    .iter()
                    .map(|f| &f.message)
                    .collect::<Vec<_>>()
            );
        }
    }
}

/// The third review's bypasses (B1): each exited 0 after `cat missing.txt
/// ||` and got a plan.
pub(crate) const REVIEW3_BYPASSES: &[&str] = &[
    "test x -o \"$V\"",
    "[ x -o \"$V\" ]",
    "test x -o \"$(cat a)\"",
    "test x -a x -o \"$V\"",
    "test x -o ! \"$V\"",
    "test 1 -eq 1 -o \"$V\"",
    "test -z \"\" -o \"$V\"",
    "test \"(\" x \")\" -o \"$V\"",
    "test ! \"\" -o \"$V\"",
    "[ \"x$V\" = \"x$V\" ]",
    "test \"$V$V\" = \"$V$V\"",
    "test \"x$V\" != y",
    "test \"x$V\" '>' a",
    "test \"a$V\" '<' b",
    "! [ \"x$V\"",
    "! [ x \"y$V\"",
    "! test \"x$V\" = y",
    "! test \"x$V\" -eq 1",
    "exit 0\"$(true)\"",
    "exit \"$(true)0\"",
    "exit 0$(true)",
    "for i in a; do X=; exit $X; done",
    "for i in a; do true; exit $(true); done",
    "for i in a; do true; exit $(false); done",
    "X=1 2>&1",
    "X=1 >&2",
    "X=$(true) 2>&1",
    "X=1 <<EOF\nx\nEOF",
    "export X <<EOF\nx\nEOF",
    "export -p X",
    "export -- X",
    "export X=1 -p",
    "sleep 0",
    "seq 1 0",
    "cat a | test x -o \"$V\"",
    "false || test x -o \"$V\"",
    "for i in a; do test x -o \"$V\"; done",
    "until test x -o \"$V\"; do cat a; done",
];

/// Third-review findings that exit 0 only because writing output never
/// failed: with B3 (a write error fails the built-in) each can fail, so it
/// is a near miss on the list, not a form. kapsel-cli's
/// `tests/r001_search.rs` shows each failing on a broken pipe.
pub(crate) const REVIEW3_CAN_FAIL: &[&str] = &["export -p", "export -p -p", "date", "date +%Y"];

#[test]
fn every_review_finding_is_on_the_list() {
    let examples: Vec<&str> = FORMS
        .iter()
        .flat_map(|f| f.refused.iter().copied())
        .collect();
    let near: Vec<&str> = FORMS.iter().flat_map(|f| f.kept.iter().copied()).collect();
    for rhs in REVIEW3_BYPASSES.iter().chain(super::REVIEW2_BYPASSES) {
        assert!(r001_refused(rhs), "{rhs:?}: {:?}", rules(rhs));
        // On the list: the example itself, or a form whose example has the
        // same shape (checked by hand once; listed here so a new finding
        // must be placed).
        let placed = examples.contains(rhs)
            || ON_THE_LIST_AS
                .iter()
                .any(|(r, id)| r == rhs && FORMS.iter().any(|f| f.id == *id));
        assert!(placed, "{rhs:?} is not an example in r001::FORMS");
    }
    for rhs in REVIEW3_CAN_FAIL {
        assert!(!r001_refused(rhs), "{rhs:?}");
        assert!(
            near.contains(rhs),
            "{rhs:?} is not a near miss in r001::FORMS"
        );
    }
    // `while ! [ "x$V"; do cat a; done` loops forever: legal, but not 0.
    assert!(!r001_refused("while ! [ \"x$V\"; do cat a; done"));
    assert!(!r001_refused("while ! [ \"x$V\"; do :; done"));
}

/// The fourth review's missed forms: each exits 0 after `cat missing.txt ||`
/// and got a plan on afab2b8. Each is an example in r001::FORMS (F09, F11).
const REVIEW4_BYPASSES: &[&str] = &[
    "for i in a; do while true; do exit 0; done; done",
    "while true; do while true; do exit 0; done; done",
    "while cat missing2; do while true; do exit 0; done; done",
    "for i in a; do cat a && exit 0; true; done",
    "seq -- 2 1",
    "seq -w 1 0",
    "seq -s , 1 0",
];

/// The fourth review's false refusals: refused on afab2b8 as always 0, but
/// each can fail (the status it exits with after `cat missing.txt ||`, as
/// the binary runs it in an empty directory, follows each).
pub(crate) const REVIEW4_CAN_FAIL: &[(&str, &str, i32)] = &[
    ("", "for i in a; do printf \"%d\" x; exit; done", 1),
    ("", "for i in a; do printf \"%q\" x; exit; done", 1),
    ("", "for i in a; do printf; exit; done", 2),
    ("", "for i in a; do echo hi > /etc/nope; exit; done", 1),
    ("IFS=0; ", "for i in a; do X=0; exit $X; done", 2),
];

#[test]
fn review4_bypasses_are_refused_and_its_false_refusals_are_not() {
    for rhs in REVIEW4_BYPASSES {
        let src = format!("cat missing.txt || {rhs}\n");
        assert!(r001_refused(rhs), "{rhs:?}: {:?}", rules(&src));
    }
    let examples: Vec<&str> = FORMS
        .iter()
        .flat_map(|f| f.refused.iter().copied())
        .collect();
    for rhs in &REVIEW4_BYPASSES[..2] {
        assert!(examples.contains(rhs), "{rhs:?} is not an example");
    }
    for (pre, rhs, _) in REVIEW4_CAN_FAIL {
        let src = format!("{pre}cat missing.txt || {rhs}\n");
        assert!(
            !rules(&src).contains(&"KS-R001".to_string()),
            "{src:?} is refused: {:?}",
            findings(&run(&src))
                .iter()
                .map(|f| &f.message)
                .collect::<Vec<_>>()
        );
    }
    // The same with the IFS assignment anywhere before, or none: the value
    // of an unquoted `$X` splits on an IFS the run may inherit.
    for src in [
        "IFS=0\ncat a\ncat missing.txt || for i in a; do X=0; exit $X; done\n",
        "cat missing.txt || for i in a; do X=0; exit $X; done\n",
        "cat missing.txt || ! cat a | for i in a; do X=1; exit $X; done\n",
    ] {
        assert!(!rules(src).contains(&"KS-R001".to_string()), "{src:?}");
    }
    // Quoted, the value is known whatever IFS holds; unquoted and empty, it
    // is no field whatever IFS holds.
    for rhs in [
        "for i in a; do X=0; exit \"$X\"; done",
        "! cat a | for i in a; do X=1; exit \"$X\"; done",
        "for i in a; do X=; exit $X; done",
    ] {
        assert!(r001_refused(rhs), "{rhs:?}");
        assert!(r001_refused(&format!("{rhs}\n")), "{rhs:?}");
    }
    // REQ-KS-029: `echo` / `printf` return 1 when writing fails (the status
    // model's M18 / M20), and a bare `exit` after them passes it on, so none
    // of these is 0 in every outcome (v0.3.0 refused the first four;
    // kapsel-cli's `tests/r001_search.rs` shows them exiting 1 on a broken
    // pipe). Ones that write no byte, or onto `/dev/null`, cannot fail (M28,
    // M29) and stay refused.
    for rhs in [
        "for i in a; do echo -n; exit; done",
        "for i in a; do printf '%s'; exit; done",
        "for i in a; do printf ''; exit; done",
        "for i in a; do echo hi > /dev/null; exit; done",
        "for i in a; do printf '%s\\n' x >> /dev/null; exit; done",
    ] {
        assert!(r001_refused(rhs), "{rhs:?}");
    }
    for rhs in [
        "for i in a; do echo hi; exit; done",
        "for i in a; do echo hi > /dev/null >&2; exit; done",
        "for i in a; do printf %d x > /dev/null; exit; done",
        "for i in a; do printf x; exit; done",
        "for i in a; do printf -- '%-5.2s|%b|%c|%%\\c' x 'y\\n' z; exit; done",
        "for i in a; do printf '%*s' x y; exit; done",
        "for i in a; do printf '%.*s' x y; exit; done",
        "for i in a; do printf '%i' 1; exit; done",
        "for i in a; do printf '%'; exit; done",
        "for i in a; do printf -v x; exit; done",
        "for i in a; do printf \"$V\"; exit; done",
        "for i in a; do echo \"$(cat a)\"; exit; done",
        "for i in a; do echo hi 2>&1; exit; done",
        "for i in a; do echo hi > out.txt; exit; done",
    ] {
        assert!(!r001_refused(rhs), "{rhs:?}");
    }
    // `printf` that certainly fails, under `!` (the search found `! printf
    // %q x` once failing `printf` was in its grammar); `\c` or `%b` before
    // the bad directive can stop the output first.
    for rhs in [
        "! printf",
        "! printf %q x",
        "! printf -- -x",
        "! printf 'a%'",
    ] {
        assert!(r001_refused(rhs), "{rhs:?}");
    }
    for rhs in [
        "! printf 'a\\c%q'",
        "! printf '%b%q' 'x\\c'",
        "! printf %d x",
        "! printf %s x",
    ] {
        assert!(!r001_refused(rhs), "{rhs:?}");
    }
}

/// Review findings that are covered by a form without being its literal
/// example: (right-hand side, form id).
const ON_THE_LIST_AS: &[(&str, &str)] = &[
    ("exit -0", "F03"),
    ("test x -a y", "F05"),
    ("test '(' x ')'", "F05"),
    ("test x\"$(false)\"", "F05"),
];

#[test]
fn docs_carry_the_generated_table() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/first-shell.md");
    let doc = std::fs::read_to_string(&path).unwrap();
    let mut want = doc.clone();
    for (begin, end, table) in [
        (DOC_BEGIN, DOC_END, markdown_table()),
        (MODEL_BEGIN, MODEL_END, model_table()),
    ] {
        let (head, rest) = want.split_once(begin).expect("begin marker");
        let (_, tail) = rest.split_once(end).expect("end marker");
        want = format!("{head}{begin}\n{table}{end}{tail}");
    }
    if std::env::var_os("KAPSEL_BLESS").is_some() {
        std::fs::write(&path, &want).unwrap();
        return;
    }
    assert!(
        doc == want,
        "docs/first-shell.md's KS-R001 tables differ from r001::FORMS / model::MODEL; regenerate with \
         KAPSEL_BLESS=1 cargo test -p kapsel-check docs_carry"
    );
}

/// B2 (third review): the analysis asked the same questions about a loop
/// body several times per level, so a 9-deep `for` nest took 42 s. Each
/// question is now answered once per node.
///
/// The parser stops at 100 levels of nesting (two per loop), so a depth-50
/// nest is built as a tree here: the one-level loop parsed from source, then
/// wrapped in copies of itself. The deepest nest the parser accepts is
/// checked from source too.
#[test]
fn deep_loop_nests_check_in_linear_time() {
    for (kind, one, refused) in [
        (
            "for",
            "cat missing.txt || for i in a; do true; done\n",
            true,
        ),
        (
            "while",
            "cat missing.txt || while cat a; do true; done\n",
            true,
        ),
        (
            "until",
            "cat missing.txt || until false; do true; done\n",
            false,
        ),
        // No branch taken and no `else` is status 0 too.
        ("if", "cat missing.txt || if cat a; then true; fi\n", true),
        ("brace", "cat missing.txt || { cat a; true; }\n", true),
        (
            "case",
            "cat missing.txt || case x in x) cat a; true;; esac\n",
            true,
        ),
    ] {
        let depth = 50;
        let mut script = kapsel_syntax::parse(one).unwrap();
        let loop_cmd = script.items[0].rest[0].1.commands[0].clone();
        let mut cmd = loop_cmd.clone();
        for _ in 1..depth {
            let mut outer = loop_cmd.clone();
            let item = ast::AndOrList {
                first: ast::Pipeline {
                    negated: false,
                    commands: vec![cmd],
                    span: script.items[0].span,
                },
                rest: vec![],
                span: script.items[0].span,
            };
            match &mut outer {
                ast::Command::For(f) => f.body = vec![item],
                ast::Command::While(w) => w.body = vec![item],
                ast::Command::If(i) => i.branches[0].body = vec![item],
                ast::Command::Brace(g) => g.body = vec![item],
                ast::Command::Case(k) => k.clauses[0].body = vec![item],
                ast::Command::Simple(_) => unreachable!(),
            }
            cmd = outer;
        }
        script.items[0].rest[0].1.commands[0] = cmd;
        let start = std::time::Instant::now();
        let out = check(one, &script);
        let took = start.elapsed();
        eprintln!("depth-{depth} {kind} nest after ||: {took:?}");
        assert!(
            took < std::time::Duration::from_secs(5),
            "depth-{depth} {kind} nest: {took:?}"
        );
        // The for and while nests end with `true` in every body: refused.
        // The until nest never ends (its condition always fails), so it has
        // no status of its own.
        assert_eq!(matches!(out, CheckOutcome::Refused(_)), refused, "{kind}");

        // From source, at the parser's limit.
        let open = match kind {
            "for" => "for i in a; do ",
            "while" => "while cat a; do ",
            "if" => "if cat a; then ",
            "brace" => "{ cat a; ",
            "case" => "case x in x) cat a; ",
            _ => "until false; do ",
        };
        let depth = 49;
        let src = format!(
            "cat missing.txt || {}true{}\n",
            open.repeat(depth),
            match kind {
                "if" => "; fi",
                "brace" => "; }",
                "case" => ";; esac",
                _ => "; done",
            }
            .repeat(depth)
        );
        let script = kapsel_syntax::parse(&src).unwrap();
        let start = std::time::Instant::now();
        let out = check(&src, &script);
        let took = start.elapsed();
        eprintln!("depth-{depth} {kind} nest from source: {took:?}");
        assert!(took < std::time::Duration::from_secs(5), "{kind}: {took:?}");
        assert_eq!(matches!(out, CheckOutcome::Refused(_)), refused, "{kind}");
    }
}
