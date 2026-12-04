//! KS-R001's status model (REQ-KS-029): for each built-in kapsel runs and
//! each operand shape the check can tell apart, the set of statuses it can
//! return and whether it can end the script (or the enclosing `$(...)` or
//! pipeline stage) with `exit`.
//!
//! [`MODEL`] is the one table: [`classify`] reads a simple command into one
//! entry (plus the two modifier entries for a redirect or an expansion that
//! can fail), [`crate::decide`] composes the entries of a right-hand side of
//! `||` into an SMT query over 8-bit statuses, `kapsel explain KS-R001` and
//! `docs/first-shell.md` render the table ([`crate::r001::model_table`]),
//! and kapsel-cli's `tests/status_model.rs` runs every entry's probes
//! through the binary and fails when a status leaves the entry's set.
//!
//! Claims stay limited to the model: an entry with a singleton set exists
//! only where the operands decide the status before the run (`test 1`,
//! `exit 0`, `seq 1 0`); everything else gets every status the built-in can
//! return. All built-ins return 0, 1 or 2 (a write error on standard output
//! makes 0 into 1); `exit` ends the script instead of returning.

use kapsel_ast as ast;
use kapsel_plan::sem;

use crate::literal_of;
use crate::status::{self, ExitOperand, Export, TestFold};

/// A set of 8-bit statuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Set(pub [u64; 4]);

impl Set {
    pub const EMPTY: Set = Set([0; 4]);
    pub const ALL: Set = Set([u64::MAX; 4]);

    /// The set of the listed statuses.
    pub const fn of(v: &[u8]) -> Set {
        let mut s = [0u64; 4];
        let mut i = 0;
        while i < v.len() {
            s[(v[i] / 64) as usize] |= 1 << (v[i] % 64);
            i += 1;
        }
        Set(s)
    }

    pub fn contains(&self, v: u8) -> bool {
        self.0[(v / 64) as usize] & (1 << (v % 64)) != 0
    }

    pub fn union(self, o: Set) -> Set {
        Set([
            self.0[0] | o.0[0],
            self.0[1] | o.0[1],
            self.0[2] | o.0[2],
            self.0[3] | o.0[3],
        ])
    }

    pub fn is_empty(&self) -> bool {
        self.0 == [0; 4]
    }

    /// The set as maximal ranges `lo..=hi`, in order.
    pub fn ranges(&self) -> Vec<(u8, u8)> {
        let mut out = Vec::new();
        let mut start: Option<u8> = None;
        for v in 0..=255u8 {
            match (self.contains(v), start) {
                (true, None) => start = Some(v),
                (false, Some(lo)) => {
                    out.push((lo, v - 1));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(lo) = start {
            out.push((lo, 255));
        }
        out
    }
}

impl std::fmt::Display for Set {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = self
            .ranges()
            .into_iter()
            .flat_map(|(lo, hi)| match hi - lo {
                0 => vec![lo.to_string()],
                1 => vec![lo.to_string(), hi.to_string()],
                _ => vec![format!("{lo}..{hi}")],
            })
            .collect();
        write!(f, "{{{}}}", parts.join(", "))
    }
}

/// What an entry says about a command's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Returns one of these statuses and never exits.
    Returns(Set),
    /// Returns any status, or exits with any status.
    Anything,
    /// `exit N`: exits with N read as `exit` reads it, modulo 256 (2 when
    /// N is not a number).
    ExitsWithOperand,
    /// Exits with the status of the command before it.
    ExitsWithPrevious,
    /// Exits with any status (the status before it included), or returns 1
    /// (too many operands once split).
    ExitsWithAnything,
    /// Returns the status of its last command substitution, whose list runs
    /// in a subshell (composed like any other list).
    ReturnsLastSubstitution,
    /// Modifier: may also return this status without running the command.
    AlsoReturns(Set),
    /// Modifier: may also exit with this status while expanding its words.
    AlsoExits(Set),
}

impl Kind {
    /// The kind as the table shows it.
    pub fn describe(&self) -> String {
        match self {
            Kind::Returns(s) => format!("returns {s}"),
            Kind::Anything => "returns {0..255} or exits {0..255}".into(),
            Kind::ExitsWithOperand => "exits N mod 256 (2 if N is not a number)".into(),
            Kind::ExitsWithPrevious => "exits with the status before it".into(),
            Kind::ExitsWithAnything => "exits {0..255}, or returns {1}".into(),
            Kind::ReturnsLastSubstitution => "returns its last `$(...)`'s status (composed)".into(),
            Kind::AlsoReturns(s) => format!("adds: returns {s} without running it"),
            Kind::AlsoExits(s) => format!("adds: exits {s}"),
        }
    }
}

/// One entry of the model.
#[derive(Debug, Clone, Copy)]
pub struct Entry {
    /// Stable id, `M01`...
    pub id: &'static str,
    /// The built-ins it covers (Markdown inline code allowed).
    pub builtins: &'static str,
    /// The operand shape that selects it.
    pub shape: &'static str,
    pub kind: Kind,
    /// Why the set is what it is: the host code or measurement it rests on.
    pub doc: &'static str,
    /// Scripts whose last simple command reads into this entry; kapsel-cli's
    /// `tests/status_model.rs` runs each through the binary in several
    /// environments and checks the status stays in the entry's set.
    pub probes: &'static [&'static str],
}

const RET_0: Set = Set::of(&[0]);
const RET_1: Set = Set::of(&[1]);
const RET_2: Set = Set::of(&[2]);
const RET_01: Set = Set::of(&[0, 1]);
const RET_12: Set = Set::of(&[1, 2]);
const RET_012: Set = Set::of(&[0, 1, 2]);

/// The status model. Order is the order [`classify`] tries the built-in
/// entries in; `M26` and `M27` are modifiers added on top of any entry.
pub const MODEL: &[Entry] = &[
    Entry {
        id: "M01",
        builtins: "`true`, `:`",
        shape: "any operands",
        kind: Kind::Returns(RET_0),
        doc: "the host returns 0 without reading its operands or writing anything",
        probes: &["true", ":", "true x y", ": 2>&1"],
    },
    Entry {
        id: "M02",
        builtins: "`false`",
        shape: "any operands",
        kind: Kind::Returns(RET_1),
        doc: "the host returns 1 without reading its operands or writing anything",
        probes: &["false", "false x"],
    },
    Entry {
        id: "M03",
        builtins: "`test`, `[`",
        shape: "true for every value its expansions can take",
        kind: Kind::Returns(RET_0),
        doc: "each quoted expansion is tried as empty, as every operator, as a `-` word and as \
              any other word, through `kapsel_plan::sem::eval_test` (the host's own code); the \
              same word twice is the same value; an unquoted `$(false)` is no word",
        probes: &["test 1", "[ -n x ]", "test x -o \"$V\"", "test a '<' b"],
    },
    Entry {
        id: "M04",
        builtins: "`test`, `[`",
        shape: "false for every value",
        kind: Kind::Returns(RET_1),
        doc: "as M03, false in every combination",
        probes: &["test", "[ -z x ]", "test \"x$V\" = y", "test -e \"\""],
    },
    Entry {
        id: "M05",
        builtins: "`test`, `[`",
        shape: "not well-formed for every value",
        kind: Kind::Returns(RET_2),
        doc: "as M03, an error (status 2) in every combination: a missing `]`, an integer \
              comparison of a word that cannot be a number",
        probes: &["[ \"x$V\"", "test x -gt 1", "test -f a b c d"],
    },
    Entry {
        id: "M06",
        builtins: "`test`, `[`",
        shape: "false or not well-formed, depending on the expansions",
        kind: Kind::Returns(RET_12),
        doc: "as M03, never true in any combination",
        probes: &[
            "test \"$V\" -a -z x",
            "[ \"$V\" = x -a -z y ]",
            "test -z x -a \"$V\" = y",
        ],
    },
    Entry {
        id: "M07",
        builtins: "`test`, `[`",
        shape: "any other operands (file tests, unquoted expansions, values that decide)",
        kind: Kind::Returns(RET_012),
        doc: "true 0, false 1, error 2 (`basic::test`)",
        probes: &[
            "test -e a",
            "test -n \"$V\"",
            "test \"$X\" = \"$X\"",
            "[ -d d ]",
            // `"$@"` is zero or more words (none in kapsel): not one word.
            "test x \"$@\"",
            "test \"$@\" = x",
        ],
    },
    Entry {
        id: "M08",
        builtins: "`exit`",
        shape: "one operand known before the run (literal text, a quoted variable just \
                assigned literal text, next to substitutions that print nothing)",
        kind: Kind::ExitsWithOperand,
        doc: "`basic::exit` through `kapsel_plan::sem::exit_status`: white space and a sign \
              allowed, modulo 256; not a number: exits 2",
        probes: &[
            "exit 3",
            "exit 0",
            "exit 256",
            "exit -1",
            "exit x",
            "exit \" 0\"",
        ],
    },
    Entry {
        id: "M09",
        builtins: "`exit`",
        shape: "no operand once expanded",
        kind: Kind::ExitsWithPrevious,
        doc: "`basic::exit` exits with the session's status, the status of the command before it",
        probes: &[
            "false; exit",
            "true; exit",
            "cat missing; exit",
            "false; exit $(true)",
        ],
    },
    Entry {
        id: "M10",
        builtins: "`exit`",
        shape: "two or more operands",
        kind: Kind::Returns(RET_1),
        doc: "`basic::exit` reports too many arguments and returns 1 without exiting",
        probes: &["exit 1 2", "exit 0 0"],
    },
    Entry {
        id: "M11",
        builtins: "`exit`",
        shape: "an operand only the run knows",
        kind: Kind::ExitsWithAnything,
        doc: "the operand may be any number, not a number (2), split into several words \
              (returns 1) or into none (the status before it)",
        probes: &["exit $N", "exit \"$V\"", "exit $V"],
    },
    Entry {
        id: "M12",
        builtins: "assignments only",
        shape: "no `$(...)`",
        kind: Kind::Returns(RET_0),
        doc: "KC-R08 / KC-R23: the status is 0 unless a redirect fails",
        probes: &["X=1", "X=1 Y=2", "X=\"$V\""],
    },
    Entry {
        id: "M13",
        builtins: "assignments only",
        shape: "with `$(...)`",
        kind: Kind::ReturnsLastSubstitution,
        doc: "KC-R23: a failed redirect's status, else the last capture's, else 0; the \
              capture's list is composed in a subshell (an `exit` there ends only the capture)",
        probes: &["X=$(false)", "X=$(true)", "X=$(cat missing)", "X=$(exit 3)"],
    },
    Entry {
        id: "M14",
        builtins: "`export`",
        shape: "operands that are all valid names, flags as the host reads them (`-p` \
                anywhere, `--`)",
        kind: Kind::Returns(RET_0),
        doc: "`basic::export` writes nothing when it has operands and fails only on a name \
              that is not valid",
        probes: &["export X", "export X=1", "export -p X", "export -- X"],
    },
    Entry {
        id: "M15",
        builtins: "`export`",
        shape: "a name that is not valid, or a flag it rejects",
        kind: Kind::Returns(RET_12),
        doc: "not a valid identifier: 1; an unknown flag: 2 (`getopt`)",
        probes: &["export 1bad", "export -q"],
    },
    Entry {
        id: "M16",
        builtins: "`export`",
        shape: "no operand (lists the exported variables)",
        kind: Kind::Returns(RET_01),
        doc: "it writes the list; a write error on standard output makes it 1",
        probes: &["export", "export -p"],
    },
    Entry {
        id: "M17",
        builtins: "`export`",
        shape: "any other operands",
        kind: Kind::Returns(RET_012),
        doc: "an unquoted expansion may be any name or flag",
        probes: &["export X=$V", "export \"$V\""],
    },
    Entry {
        id: "M18",
        builtins: "`echo`",
        shape: "any operands",
        kind: Kind::Returns(RET_01),
        doc: "`basic::echo` returns 0; a write error on standard output makes it 1 \
              (`builtins::run`); M28 when it writes nothing that can fail",
        probes: &["echo hi", "echo", "echo -n x"],
    },
    Entry {
        id: "M19",
        builtins: "`printf`",
        shape: "literal operands it always rejects (no format, a format starting with `-`, a \
                directive it does not know that it reaches)",
        kind: Kind::Returns(RET_12),
        doc: "usage error 2, unknown directive 1 (`basic::printf`)",
        probes: &["printf", "printf %q x", "printf -- -x"],
    },
    Entry {
        id: "M20",
        builtins: "`printf`",
        shape: "any other operands",
        kind: Kind::Returns(RET_012),
        doc: "a number it cannot read is 1, a write error 1, a usage error 2",
        probes: &["printf x", "printf %d x", "printf '%s\\n' \"$V\""],
    },
    Entry {
        id: "M28",
        builtins: "`echo`",
        shape: "`-n` and no other operand, or standard output redirected to `/dev/null`",
        kind: Kind::Returns(RET_0),
        doc: "no byte reaches a stream that can fail: `builtins::run` fails a built-in only on \
              an actual write or flush error, and `/dev/null` is `Sink::null()`",
        probes: &["echo -n", "echo hi > /dev/null", "echo hi >> /dev/null"],
    },
    Entry {
        id: "M29",
        builtins: "`printf`",
        shape: "literal operands, a format whose directives are only `%s`, `%b`, `%c`, `%%` \
                (flags, width, precision as digits), and no byte to write (an empty format, or \
                only `%s` / `%b` with no operand) or standard output redirected to `/dev/null`",
        kind: Kind::Returns(RET_0),
        doc: "such a format fails only on a write, and there is none that can fail",
        probes: &["printf ''", "printf '%s'", "printf '%s\\n' x > /dev/null"],
    },
    Entry {
        id: "M21",
        builtins: "`sleep`",
        shape: "literal durations it accepts",
        kind: Kind::Returns(RET_0),
        doc: "`kapsel_plan::sem::sleep_seconds` accepts them; it writes nothing",
        probes: &["sleep 0", "sleep 0.01"],
    },
    Entry {
        id: "M22",
        builtins: "`seq`",
        shape: "literal operands whose range is empty, flags as `seq` reads them",
        kind: Kind::Returns(RET_0),
        doc: "`kapsel_plan::sem::seq_range` / `seq_past_end`: nothing to print, so no write \
              can fail",
        probes: &["seq 1 0", "seq 0", "seq -w 1 0", "seq -s , 5 1"],
    },
    Entry {
        id: "M23",
        builtins: "`seq`, `sleep`",
        shape: "literal operands they reject",
        kind: Kind::Returns(RET_12),
        doc: "an operand that is not a number: 1; a flag they reject: 2",
        probes: &["seq 0 x", "sleep x", "seq -q 1 0"],
    },
    Entry {
        id: "M24",
        builtins: "every other built-in (`cat`, `cd`, `pwd`, `grep`, `ls`, `date`, `seq`, \
                   `sleep`, ...)",
        shape: "any operands",
        kind: Kind::Returns(RET_012),
        doc: "every built-in returns 0, 1 or 2: success, failure (1, or 1 for a write error), \
              usage error (2)",
        probes: &[
            "cat a",
            "cat missing",
            "cat -Z a",
            "cd d",
            "cd missing",
            "pwd",
            "seq 1",
            "grep x a",
            "grep y a",
            "grep",
            "ls",
            "head -n 1 a",
            "head -n x a",
            "wc -l a",
            "mkdir m",
            "rm missing",
            "sort a",
            "date",
            "date +%Y",
            "base64 a",
            "sha256sum a",
        ],
    },
    Entry {
        id: "M25",
        builtins: "a command name that is not literal, or not a built-in",
        shape: "any operands",
        kind: Kind::Anything,
        doc: "the name is the run's: it may be `exit` (any status) or any built-in",
        probes: &[],
    },
    Entry {
        id: "M26",
        builtins: "modifier",
        shape: "a redirect that can fail (anything but fd 1 onto 2 or 2 onto 1, a heredoc \
                without `$(...)`, `/dev/null`)",
        kind: Kind::AlsoReturns(RET_1),
        doc: "`Shell::call`: a redirect that fails returns 1 and the command does not run (an \
              `exit` does not exit)",
        probes: &[
            "true > out.txt",
            "exit 0 > out.txt",
            "X=1 > out.txt",
            "true < missing",
        ],
    },
    Entry {
        id: "M27",
        builtins: "modifier",
        shape: "an expansion that can fail: `${X:?}`, `${X?}`, a trim (`${X%p}`, `${X%%p}`, \
                `${X#p}`, `${X##p}`), a `$(( ))` that reads a variable or divides, takes a \
                remainder or shifts by what is not a constant in range",
        kind: Kind::AlsoExits(RET_2),
        doc: "KC-R27 / KC-R28: exits 2 while expanding the words; `Shell::param` stops a trim \
              whose matching work passes `TRIM_BUDGET` (a long value) with status 2",
        probes: &[
            "true ${U:?}",
            "true $((1/0))",
            "X=$((V+1))",
            "true \"${V%x}\"",
            "X=${V#x}",
            "true ${V%%x}",
            "true \"${V##x}\"",
        ],
    },
];

/// The entry with this id.
pub fn entry(id: &str) -> &'static Entry {
    MODEL
        .iter()
        .find(|e| e.id == id)
        .unwrap_or_else(|| panic!("no model entry {id}"))
}

/// One way a simple command can end.
#[derive(Debug, Clone)]
pub(crate) enum Alt<'a> {
    Returns(Set),
    Exits(Set),
    ExitsWithPrevious,
    /// Returns the status of this substitution's list, run in a subshell.
    ReturnsOf(&'a ast::Script),
}

/// A simple command read through the model: the entries it falls under and
/// the outcomes they allow.
#[derive(Debug, Clone)]
pub(crate) struct Leaf<'a> {
    pub entries: Vec<&'static Entry>,
    pub alts: Vec<Alt<'a>>,
}

impl Leaf<'_> {
    fn add(&mut self, id: &str) {
        let e = entry(id);
        self.entries.push(e);
        match e.kind {
            Kind::Returns(s) | Kind::AlsoReturns(s) => self.alts.push(Alt::Returns(s)),
            Kind::AlsoExits(s) => self.alts.push(Alt::Exits(s)),
            Kind::Anything => {
                self.alts.push(Alt::Returns(Set::ALL));
                self.alts.push(Alt::Exits(Set::ALL));
            }
            Kind::ExitsWithPrevious => self.alts.push(Alt::ExitsWithPrevious),
            Kind::ExitsWithAnything => {
                self.alts.push(Alt::Exits(Set::ALL));
                self.alts.push(Alt::Returns(RET_1));
            }
            // Filled in by the caller, which has the operand or the script.
            Kind::ExitsWithOperand | Kind::ReturnsLastSubstitution => {}
        }
    }

    /// The outcomes as text, for messages: `returns {0}`, `exits {3}`.
    pub fn describe(&self) -> String {
        let mut v: Vec<String> = Vec::new();
        for a in &self.alts {
            v.push(match a {
                Alt::Returns(s) => format!("returns {s}"),
                Alt::Exits(s) => format!("exits {s}"),
                Alt::ExitsWithPrevious => "exits with the status before it".into(),
                Alt::ReturnsOf(_) => "returns its last `$(...)`'s status".into(),
            });
        }
        v.join(" or ")
    }
}

/// Test-only fault injection (REQ-KS-029's negative controls): a planted
/// model or composition bug, which the regression suite must catch.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Plant {
    None,
    /// `test` / `[` with operands the check cannot decide modelled as {0}.
    TestAlwaysTrue,
    /// `!` composed as if it were absent.
    NegationIgnored,
    /// Every solver call gives no verdict.
    SolverError,
    /// The "some outcome exists" query gives no verdict.
    SolverErrorOnOutcome,
    /// A quoted `"$@"` read as exactly one word.
    DollarAtOneField,
    /// A trim operator (`${X%p}`, ...) modelled as unable to fail.
    TrimCannotFail,
    /// `echo` / `printf` that write nothing, or onto `/dev/null`, modelled
    /// as able to fail on a write.
    NothingWrittenCanFail,
}

#[cfg(test)]
thread_local! {
    pub(crate) static PLANT: std::cell::Cell<Plant> = const { std::cell::Cell::new(Plant::None) };
}

#[cfg(test)]
pub(crate) fn planted() -> Plant {
    PLANT.get()
}

/// `echo` / `printf` that write no byte, or write onto `/dev/null`
/// (M28 / M29), except under the planted bug that forgets it.
fn writes_nothing(nothing: bool) -> bool {
    #[cfg(test)]
    if planted() == Plant::NothingWrittenCanFail {
        return false;
    }
    nothing
}

/// Reads a simple command into the model. `known`: variables the list just
/// set to literal text (`X=`, `X=1`), for `exit "$X"`.
pub(crate) fn classify<'a>(s: &'a ast::SimpleCommand, known: &[(String, String)]) -> Leaf<'a> {
    let mut leaf = Leaf {
        entries: Vec::new(),
        alts: Vec::new(),
    };
    let name = s.words.first().and_then(literal_of);
    match name.as_deref() {
        None if s.words.is_empty() => match status::last_capture(s) {
            None => leaf.add("M12"),
            Some(script) => {
                leaf.add("M13");
                leaf.alts.push(Alt::ReturnsOf(script));
            }
        },
        None => leaf.add("M25"),
        Some("true" | ":") => leaf.add("M01"),
        Some("false") => leaf.add("M02"),
        Some("test" | "[") => leaf.add(match status::test_status(s) {
            Some(TestFold::True) => "M03",
            Some(TestFold::False) => "M04",
            Some(TestFold::Malformed) => "M05",
            Some(TestFold::Fails) => "M06",
            None => {
                #[cfg(test)]
                if planted() == Plant::TestAlwaysTrue {
                    leaf.add("M07");
                    leaf.alts = vec![Alt::Returns(RET_0)];
                    return leaf;
                }
                "M07"
            }
        }),
        Some("exit") => match status::exit_operand(s, known) {
            Some(ExitOperand::Known(n)) => {
                leaf.add("M08");
                let st = sem::exit_status(&n).unwrap_or(2);
                leaf.alts.push(Alt::Exits(Set::of(&[st])));
            }
            Some(ExitOperand::Bare) => leaf.add("M09"),
            Some(ExitOperand::Many) => leaf.add("M10"),
            None => leaf.add("M11"),
        },
        Some("export") => leaf.add(match status::export_model(s) {
            Some(Export::Zero) => "M14",
            Some(Export::Fails) => "M15",
            Some(Export::List) => "M16",
            None => "M17",
        }),
        Some("echo")
            if writes_nothing(status::echo_writes_nothing(s) || status::stdout_null(s)) =>
        {
            leaf.add("M28")
        }
        Some("echo") => leaf.add("M18"),
        Some("printf") => leaf.add(match status::literal_words(s) {
            Some(ops) if status::printf_always_fails(&ops) => "M19",
            _ => match status::printf_only_write_fails(s) {
                Some(nothing) if writes_nothing(nothing || status::stdout_null(s)) => "M29",
                _ => "M20",
            },
        }),
        Some("sleep") if status::builtin_zero(s) => leaf.add("M21"),
        Some("seq") if status::builtin_zero(s) => leaf.add("M22"),
        Some("sleep" | "seq") if status::builtin_fails(s) => leaf.add("M23"),
        Some(n) if crate::BUILTINS.contains(&n) => leaf.add("M24"),
        Some(_) => leaf.add("M25"),
    }
    if !status::quiet(s) {
        leaf.add("M26");
    }
    if status::expansion_may_fail(s) {
        leaf.add("M27");
    }
    leaf
}

/// A simple command's outcomes in the model, for the differential test
/// (kapsel-cli `tests/status_model.rs`) that runs probes through the binary.
#[derive(Debug, Clone)]
pub struct Outcomes {
    /// The entries it reads as.
    pub entries: Vec<&'static str>,
    /// Statuses it can return.
    pub returns: Set,
    /// Statuses it can exit with.
    pub exits: Set,
    /// It can exit with the status before it.
    pub exits_with_previous: bool,
    /// It can return the status of its last `$(...)`.
    pub returns_last_capture: bool,
}

/// The model's outcomes for `s` (no variables known before it).
pub fn outcomes(s: &ast::SimpleCommand) -> Outcomes {
    let leaf = classify(s, &[]);
    let mut o = Outcomes {
        entries: leaf.entries.iter().map(|e| e.id).collect(),
        returns: Set::EMPTY,
        exits: Set::EMPTY,
        exits_with_previous: false,
        returns_last_capture: false,
    };
    for a in &leaf.alts {
        match a {
            Alt::Returns(x) => o.returns = o.returns.union(*x),
            Alt::Exits(x) => o.exits = o.exits.union(*x),
            Alt::ExitsWithPrevious => o.exits_with_previous = true,
            Alt::ReturnsOf(_) => o.returns_last_capture = true,
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn last_simple(src: &str) -> ast::SimpleCommand {
        let script = kapsel_syntax::parse(src).unwrap();
        let item = script.items.last().unwrap();
        let p = item.rest.last().map_or(&item.first, |(_, p)| p);
        match p.commands.last().unwrap() {
            ast::Command::Simple(s) => s.clone(),
            other => panic!("{src}: not a simple command: {other:?}"),
        }
    }

    /// Every probe reads into its entry (or, for the modifiers, carries it).
    #[test]
    fn every_probe_reads_into_its_entry() {
        let mut ids = std::collections::BTreeSet::new();
        for e in MODEL {
            assert!(ids.insert(e.id), "{}: duplicate id", e.id);
            for p in e.probes {
                let s = last_simple(p);
                // `exit "$X"` after `X=` reads the known value; probes do not
                // rely on it.
                let leaf = classify(&s, &[]);
                let got: Vec<&str> = leaf.entries.iter().map(|e| e.id).collect();
                assert!(got.contains(&e.id), "{} probe {p:?} reads as {got:?}", e.id);
            }
        }
    }

    #[test]
    fn sets_print_as_ranges() {
        assert_eq!(Set::of(&[0]).to_string(), "{0}");
        assert_eq!(Set::of(&[1, 2]).to_string(), "{1, 2}");
        assert_eq!(Set::of(&[0, 1, 2]).to_string(), "{0..2}");
        assert_eq!(Set::ALL.to_string(), "{0..255}");
        assert_eq!(Set::of(&[0, 255]).to_string(), "{0, 255}");
        assert!(Set::EMPTY.is_empty());
    }
}
