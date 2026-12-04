//! KS-R001: the right-hand sides of `||` that the check refuses because
//! their status is 0 in every outcome.
//!
//! Since v0.4.0 (REQ-KS-029) the decision is ordeal's: [`judge`] composes
//! the per-built-in status model ([`crate::model::MODEL`]) over the
//! right-hand side into an SMT query ([`crate::decide`]) and refuses when it
//! is unsat, with the certificate summarized in the finding. Whether an
//! arbitrary command can fail is undecidable, so the claim is limited to the
//! model (owner decision 2026-11-28): a right-hand side is refused when the
//! model's outcomes are all 0, and some that always exit 0 in practice go
//! the long way because the model gives a built-in every status it can
//! return.
//!
//! One clause is not about the status: a pipeline of two or more stages with
//! `true` or `:` as a stage is refused because that stage does no work whose
//! failure could be reported ([`idle_stage`]).
//!
//! [`FORMS`], the hand-written list of v0.3.0, stays as the regression suite:
//! every example must still be refused and every near miss kept, through
//! the check stage (`tests/r001_list.rs`) and through the binary
//! (`kapsel-cli/tests/r001_search.rs`, which also runs a generated search
//! over its grammar). `kapsel explain KS-R001` renders the model and the
//! examples ([`explain_list`]); `docs/first-shell.md` carries both tables
//! between markers ([`model_table`], [`markdown_table`], kept equal by a
//! test).

use kapsel_ast as ast;

use crate::decide::{self, Verdict};
use crate::model::MODEL;
use crate::status;

/// Why a right-hand side is refused, and the notes for the finding.
#[derive(Debug, Clone)]
pub struct Judged {
    pub why: String,
    pub notes: Vec<String>,
    /// The solver gave no verdict: refused as undecided, not as "cannot fail".
    pub undecided: bool,
}

/// The structural clause: a pipeline with `true` or `:` as a stage. Not a
/// status claim (the pipeline's status is its last stage's): the stage does
/// no work whose failure could be reported, and the stages after it read
/// nothing.
pub fn idle_stage(p: &ast::Pipeline, src: &str) -> Option<String> {
    if p.negated || p.commands.len() < 2 {
        return None;
    }
    let text = src
        .get(p.span.start as usize..p.span.end as usize)
        .unwrap_or("")
        .trim();
    p.commands.iter().find_map(|c| {
        status::simple(c).and_then(status::is_true).map(|n| {
            format!(
                "the pipeline `{text}` has `{n}` as a stage: it does no work whose failure the \
                 status could report, and the stages after it read nothing"
            )
        })
    })
}

/// At most this many leaves are named in a message.
const NAMED_LEAVES: usize = 6;

/// KS-R001's judgement of the right-hand side `p` of `||`: Some when it is
/// refused.
pub fn judge(p: &ast::Pipeline, src: &str) -> Option<Judged> {
    if let Some(why) = idle_stage(p, src) {
        return Some(Judged {
            why,
            notes: vec![
                "a stage that is `true` or `:` is refused whatever the status (not a status \
                 claim: the pipeline's status is its last stage's)"
                    .to_string(),
            ],
            undecided: false,
        });
    }
    let d = decide::decide(p, src);
    match &d.verdict {
        Verdict::AlwaysZero { .. } => {}
        // Fail closed: no verdict from the solver is not "can fail".
        Verdict::Undecided(reason) => {
            return Some(Judged {
                why: format!("ordeal gave no verdict ({reason})"),
                notes: vec![format!(
                    "refused because undecided: KS-R001 fails closed (REQ-KS-029); the QF_BV query \
                     (sha256:{}, {} leaves) had no sat or unsat answer",
                    crate::sha256_hex(&d.query),
                    d.leaves.len()
                )],
                undecided: true,
            });
        }
        // Proven: no outcome (a loop that never ends), or one that fails.
        Verdict::NoOutcome | Verdict::CanFail { .. } => return None,
    }
    let mut seen = Vec::new();
    for l in &d.leaves {
        let item = format!("`{}` {} ({})", l.text, l.outcomes, l.entries.join("+"));
        if !seen.contains(&item) {
            seen.push(item);
        }
    }
    let more = seen.len().saturating_sub(NAMED_LEAVES);
    seen.truncate(NAMED_LEAVES);
    let mut leaves = seen.join(", ");
    if more > 0 {
        leaves.push_str(&format!(" and {more} more"));
    }
    Some(Judged {
        why: format!(
            "in the status model it ends with status 0 in every outcome (ordeal: no choice of \
             the leaves' outcomes gives another status; leaves: {leaves})"
        ),
        notes: vec![format!(
            "decided by ordeal over KS-R001's status model (`kapsel explain KS-R001`): the QF_BV \
             query \"some outcome is not 0\" (sha256:{}, {} leaves) is unsat with an \
             ordeal-cert/v5 certificate; `kapsel_check::decide::decide` re-derives both",
            crate::sha256_hex(&d.query),
            d.leaves.len()
        )],
        undecided: false,
    })
}

/// One form of right-hand side the check refuses.
#[derive(Debug, Clone, Copy)]
pub struct Form {
    /// Stable id, `F01`...
    pub id: &'static str,
    /// What the form is, in one sentence (Markdown inline code allowed).
    pub construct: &'static str,
    /// Right-hand sides of this form: each refused after `cat missing.txt ||`.
    pub refused: &'static [&'static str],
    /// Near misses that can fail: each gets a plan (no KS-R001).
    pub kept: &'static [&'static str],
}

/// The v0.3.0 list, now the regression suite of the decided check. Every
/// right-hand side the three reviews of v0.3.0 found is an example of one of
/// these. Two v0.3.0 examples moved to the near misses with REQ-KS-029
/// (`echo hi; exit` and `printf '%s\n' x; exit` in a loop): the model gives
/// `echo` and `printf` status 1 on a write error, and the bare `exit` passes
/// it on (a broken pipe makes them exit 1). `echo -n` and `printf '%s'` write
/// nothing, and `> /dev/null` cannot fail (M28, M29): those stay refused.
pub const FORMS: &[Form] = &[
    Form {
        id: "F01",
        construct: "`true` or `:`, with any arguments whose expansion cannot fail (a trim of a \
                    long value can: KS-R001 model entry M27), and only redirects that cannot fail (fd 1 \
                    onto 2 or 2 onto 1, a heredoc, `/dev/null`)",
        refused: &["true", ":", "true x y", "true > /dev/null", ": 2>&1"],
        kept: &[": > out.txt", "true \"${V%x}\""],
    },
    Form {
        id: "F02",
        construct: "a pipeline with `true` or `:` as a stage (it does no work whose failure \
                    could be reported), or whose last stage is one of these forms",
        refused: &[
            "true | cat",
            "cat a | true",
            "echo x | : | cat",
            "cat a | test x -o \"$V\"",
        ],
        kept: &["cat a | grep x", "cat a | grep x | grep y"],
    },
    Form {
        id: "F03",
        construct: "`exit N` where N, read as `exit` reads it (white space, sign, modulo 256), is \
                    0; known text next to a substitution of a command that prints nothing \
                    counts as the operand",
        refused: &[
            "exit 0",
            "exit 256",
            "exit -256",
            "exit +0",
            "exit \" 0\"",
            "exit 0\"$(true)\"",
            "exit \"$(true)0\"",
            "exit 0$(true)",
        ],
        kept: &[
            "exit 1",
            "exit x",
            "exit 1 2",
            "exit $N",
            "exit 0 > out.txt",
        ],
    },
    Form {
        id: "F04",
        construct: "a bare `exit`, or one whose operand expands to nothing (an unquoted \
                    `$(true)`, or `$X` just after `X=`), after a command whose status is 0 \
                    (`echo` and `printf` are 0 only when they write nothing, or onto `/dev/null`: \
                    a write error makes them 1)",
        refused: &[
            "for i in a; do X=1; exit; done",
            "for i in a; do X=; exit $X; done",
            "for i in a; do true; exit $(true); done",
            "for i in a; do true; exit $(false); done",
            "for i in a; do echo -n; exit; done",
            "for i in a; do printf '%s'; exit; done",
            "for i in a; do echo hi > /dev/null; exit; done",
        ],
        kept: &[
            "exit",
            "for i in a; do echo hi; exit; done",
            "for i in a; do printf '%s\\n' x; exit; done",
            "for i in a; do cat a; exit; done",
            "for i in a; do X=1; exit $X; done",
            "for i in a; do printf %q x; exit; done",
            "for i in a; do printf; exit; done",
            "for i in a; do echo hi > out.txt; exit; done",
        ],
    },
    Form {
        id: "F05",
        construct: "a `test` / `[` that is true for every value its expansions can take: each \
                    quoted expansion is tried as empty, as every operator, as a `-` word and as \
                    any other word; the known text a value starts with decides a comparison; \
                    the same word twice is the same value; an unquoted `$(false)` is no word",
        refused: &[
            "test 1",
            "[ -n x ]",
            "test x -o y",
            "test a '<' b",
            "test \"x$(false)\"",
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
            "test \"$V$V\" != -o",
            "false || test x -o \"$V\"",
        ],
        kept: &[
            "test -n \"$V\"",
            "test \"$X\" = \"$X\"",
            "[ $X = y ]",
            "[ -e f ]",
            "test \"x$V\" = xy",
            "test x -o \"$V\" -eq 1",
        ],
    },
    Form {
        id: "F06",
        construct: "`!` of a command that always fails: `false`; `exit` with two operands (too many arguments, no exit); a bare `exit` in the last stage of a pipeline after a failure (also in a loop that runs once), or `exit \"$X\"` there just after `X=1`; `exit 0` with a redirect (it exits 0 or its redirect fails); `seq` or `sleep` with literal operands they reject; `printf` with no format, or a directive it does not know (`%q`) that it reaches; a test that is false or not \
                    well-formed for every value (a missing `]` after a word that starts with \
                    known text, a comparison the known text decides, an integer comparison of \
                    a word that cannot be a number, a file test on `\"\"`); `export` of a name \
                    that is not valid or with a flag it rejects; assignments whose last \
                    `$(...)` always fails",
        refused: &[
            "! false",
            "! [ -z x ]",
            "! [ \"x$V\"",
            "! [ x \"y$V\"",
            "! test \"x$V\" = y",
            "! test \"x$V\" -eq 1",
            "! test -e \"\"",
            "! export 1bad",
            "! export -q",
            "! X=$(false)",
            "! exit 1 2",
            "! cat a | exit 1 2",
            "! cat a | for i in a; do exit; done",
            "! seq 0 x",
            "! sleep x",
            "! printf",
            "! printf %q x",
            "! exit 0 > out.txt",
            "! for i in b; do cat a | exit; done",
            "! cat a | for i in a; do X=1; exit \"$X\"; done",
        ],
        kept: &[
            "! cat a",
            "! test -e a",
            "! test \"$V\"",
            "! export X",
            "! test x \"$@\"",
        ],
    },
    Form {
        id: "F07",
        construct: "assignments with no command name and no `$(...)`, or whose last `$(...)` \
                    always ends with 0, with no expansion that can fail (M27) and only redirects that cannot \
                    fail",
        refused: &[
            "X=1",
            "X=1 Y=2",
            "X=$(true)",
            "X=1 2>&1",
            "X=1 >&2",
            "X=$(true) 2>&1",
            "X=1 <<EOF\nx\nEOF",
            "X=1 > /dev/null",
        ],
        kept: &[
            "X=$(false)",
            "X=$(cat a)",
            "X=1 > out.txt",
            "X=$(false) 2>&1",
            "X=${V#x}",
        ],
    },
    Form {
        id: "F08",
        construct: "`export` with at least one operand, every operand a valid name (a value \
                    only in double quotes), flags as the host reads them (`-p` anywhere, `--`), \
                    and only redirects that cannot fail",
        refused: &[
            "export X",
            "export X=1",
            "export X=\"$V\"",
            "export -p X",
            "export -- X",
            "export X=1 -p",
            "export X <<EOF\nx\nEOF",
        ],
        kept: &[
            "export",
            "export -p",
            "export -p -p",
            "export X=$V",
            "export 1bad",
            "export X > out.txt",
        ],
    },
    Form {
        id: "F09",
        construct: "built-ins that print nothing and cannot fail with these literal operands: \
                    `sleep` with durations it accepts; `seq` with a range that is empty, its \
                    flags read as `seq` reads them (`--`, `-w`, `-s SEP`)",
        refused: &[
            "sleep 0",
            "seq 1 0",
            "seq 0",
            "seq 5 1",
            "seq -- 2 1",
            "seq -w 1 0",
            "seq -s , 1 0",
        ],
        kept: &[
            "seq 1",
            "seq 0 x",
            "date",
            "date +%Y",
            "sleep x",
            "seq -w 1",
            "seq -q 1 0",
        ],
    },
    Form {
        id: "F10",
        construct: "a `for` loop with no items (none, or only unquoted `$(...)` of commands \
                    that print nothing)",
        refused: &[
            "for i in; do false; done",
            "for i in $(false); do cat a; done",
        ],
        kept: &["for i in $L; do false; done"],
    },
    Form {
        id: "F11",
        construct: "a loop whose body never runs (`while` of what always fails, `until` of what \
                    is always 0), whose body always ends with one of these forms (and whose \
                    condition does not loop forever or exit; an `exit` the body may run \
                    before that exits with status 0), or whose condition certainly exits with \
                    status 0, or whose body certainly runs and exits with status 0 (a `for` \
                    with an item, a `while` / `until` whose condition never stops it, also \
                    nested in another loop)",
        refused: &[
            "while false; do cat a; done",
            "until true; do cat a; done",
            "until test x -o \"$V\"; do cat a; done",
            "for i in a; do test x -o \"$V\"; done",
            "for i in a; do export Y=1; done",
            "while exit 0; do cat a; done",
            "for i in a; do exit 0; false; done",
            "for i in a; do while true; do exit 0; done; done",
            "while true; do while true; do exit 0; done; done",
            "while cat a; do while true; do exit 0; done; done",
            "for i in a; do cat a && exit 0; true; done",
        ],
        kept: &[
            "while cat a; do exit 3; done",
            "for i in a; do cat a || exit 1; true; done",
            "for i in a; do cat $i; done",
            "for i in a; do cat a && exit 3; true; done",
            "for i in a; do while true; do cat a && exit 0; exit 4; done; done",
        ],
    },
];

/// One example as one line: a heredoc's newlines shown as ` ⏎ `.
fn one_line(s: &str) -> String {
    s.replace('\n', " ⏎ ")
}

/// Markdown code for an example inside a table cell.
fn cell_code(s: &str) -> String {
    let s = one_line(s).replace('|', "\\|");
    if s.contains('`') {
        format!("`` {s} ``")
    } else {
        format!("`{s}`")
    }
}

/// The list as the Markdown table `docs/first-shell.md` carries.
pub fn markdown_table() -> String {
    let mut out = String::from(
        "| Form | Refused after `cmd \\|\\|` | Examples (refused) | Near misses (not refused) |\n\
         |---|---|---|---|\n",
    );
    for f in FORMS {
        let ex: Vec<String> = f.refused.iter().map(|e| cell_code(e)).collect();
        let kept: Vec<String> = f.kept.iter().map(|e| cell_code(e)).collect();
        out.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            f.id,
            f.construct.replace('|', "\\|"),
            ex.join(", "),
            kept.join(", ")
        ));
    }
    out
}

/// The status model as the Markdown table `docs/first-shell.md` carries.
pub fn model_table() -> String {
    let mut out = String::from(
        "| Entry | Built-in | Operand shape | Outcomes | Why |\n|---|---|---|---|---|\n",
    );
    for e in MODEL {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            e.id,
            e.builtins.replace('|', "\\|"),
            e.shape.replace('|', "\\|"),
            e.kind.describe().replace('|', "\\|"),
            e.doc.replace('|', "\\|"),
        ));
    }
    out
}

/// Wraps `text` at `width` columns, each line after the first indented by
/// `indent`.
fn wrap(text: &str, width: usize, indent: &str) -> String {
    let mut out = String::new();
    let mut line = String::new();
    for w in text.split_whitespace() {
        if !line.is_empty() && line.len() + 1 + w.len() > width {
            out.push_str(&line);
            out.push('\n');
            out.push_str(indent);
            line.clear();
        } else if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(w);
    }
    out.push_str(&line);
    out
}

/// The model and the examples as plain text for `kapsel explain KS-R001`.
pub fn explain_list() -> String {
    let mut out = String::from("The status model (one entry per built-in and operand shape):\n\n");
    for e in MODEL {
        let head = format!(
            "{}  {}, {}: {}",
            e.id,
            e.builtins,
            e.shape,
            e.kind.describe()
        );
        out.push_str(&wrap(&head, 72, "     "));
        out.push('\n');
        out.push_str("     ");
        out.push_str(&wrap(&format!("({})", e.doc), 67, "     "));
        out.push('\n');
    }
    out.push_str(
        "\nExamples (the regression suite: each is refused, each near miss gets a plan):\n\n",
    );
    for f in FORMS {
        out.push_str(&format!("{}  {}\n", f.id, f.construct));
        let ex: Vec<String> = f.refused.iter().map(|e| one_line(e)).collect();
        out.push_str(&format!("     refused:  {}\n", ex.join("   ")));
        let kept: Vec<String> = f.kept.iter().map(|e| one_line(e)).collect();
        out.push_str(&format!("     not:      {}\n", kept.join("   ")));
    }
    out
}

/// The markers around the table in `docs/first-shell.md`.
pub const DOC_BEGIN: &str = "<!-- KS-R001 forms: generated from kapsel-check src/r001.rs -->";
pub const DOC_END: &str = "<!-- end of KS-R001 forms -->";

/// The markers around the model table in `docs/first-shell.md`.
pub const MODEL_BEGIN: &str =
    "<!-- KS-R001 status model: generated from kapsel-check src/model.rs -->";
pub const MODEL_END: &str = "<!-- end of KS-R001 status model -->";
