//! KS-R001's published list (`crate::r001::FORMS`, owner decision
//! 2026-11-28): every example is refused, every near miss gets a plan, every
//! right-hand side the reviews found is on the list, `docs/first-shell.md`
//! carries the same table, and the analysis is linear in nesting depth.

use super::*;
use crate::r001::{DOC_BEGIN, DOC_END, FORMS, markdown_table};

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
    let (head, rest) = doc.split_once(DOC_BEGIN).expect("begin marker");
    let (_, tail) = rest.split_once(DOC_END).expect("end marker");
    let want = format!("{head}{DOC_BEGIN}\n{}{DOC_END}{tail}", markdown_table());
    if std::env::var_os("KAPSEL_BLESS").is_some() {
        std::fs::write(&path, &want).unwrap();
        return;
    }
    assert!(
        doc == want,
        "docs/first-shell.md's KS-R001 table differs from r001::FORMS; regenerate with \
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
            _ => "until false; do ",
        };
        let depth = 49;
        let src = format!(
            "cat missing.txt || {}true{}\n",
            open.repeat(depth),
            "; done".repeat(depth)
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
