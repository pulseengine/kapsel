//! KS-R001 against the real binary (BL-1, second review of v0.3.0; B3,
//! third review).
//!
//! KS-R001 refuses `|| true`, `|| :` and every right-hand side the status
//! model makes 0 in every outcome (REQ-KS-029, decided by ordeal); the v0.3.0
//! list of forms (`kapsel_check::r001::FORMS`) is its regression suite. This
//! file is the oracle for that list:
//!
//! - every example of the list, and every bypass the reviews found, is
//!   refused through the binary;
//! - a generated search over the grammar the list documents (tests with
//!   quoted expansions on either side of `-o`, literal-led comparisons,
//!   `exit` with silent substitutions, assignments and `export` with
//!   redirects, `export -p` / `--`, `seq`, `sleep`, loops nested four deep,
//!   and the list's own examples and near misses) runs every right-hand side
//!   that gets a plan in scratch environments. One that exits 0 in all of
//!   them is a bypass, unless a construct on the counted allowlist earned
//!   it: the allowlist holds constructs that are 0 in these environments but
//!   fail in another, and each entry names that witness environment. The
//!   right-hand side is excused only if it fails when run in the witness
//!   environment of one of its constructs; a construct that is merely present
//!   excuses nothing.
//!
//! Each allowlist entry also has its own test showing the witness failing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kapsel_check::r001::FORMS;
use kapsel_plan::CheckOutcome;

fn kapsel() -> PathBuf {
    assert_cmd::cargo::cargo_bin("kapsel")
}

/// The second review's list: each exited 0 after `cat missing.txt ||`.
const REVIEW2_BYPASSES: &[&str] = &[
    "for i in; do false; done",
    "X=1",
    "X=1 Y=2",
    "export X=1",
    "export X",
    "exit -256",
    "exit +0",
    "exit -0",
    "exit \" 0\"",
    "test x -o y",
    "test x -a y",
    "test '(' x ')'",
    "test a '<' b",
    "test \"x$(false)\"",
    "test x\"$(false)\"",
    "for i in a; do X=1; exit; done",
    "for i in a; do export Y=1; done",
];

fn refused_through_the_binary(rhs: &str, dir: &Path) {
    let o = Command::new(kapsel())
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("KAPSEL_HOME", dir.join("home"))
        .args(["-c", &format!("cat missing.txt || {rhs}\n")])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(65), "{rhs:?}: {err}");
    assert!(err.contains("KS-R001"), "{rhs:?}: {err}");
}

/// The list's examples include every bypass of the third review (the check
/// stage's `r001_list` tests place each one).
#[test]
fn the_list_and_the_review_bypasses_are_refused_through_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    for rhs in REVIEW2_BYPASSES
        .iter()
        .chain(FORMS.iter().flat_map(|f| f.refused.iter()))
    {
        refused_through_the_binary(rhs, dir.path());
    }
}

/// The fourth review's false refusals, through the binary: each was refused
/// as always 0 on afab2b8, and each gets a plan and exits with the status
/// that follows it.
#[test]
fn review4_false_refusals_run_and_fail() {
    let dir = tempfile::tempdir().unwrap();
    for (script, want) in [
        (
            "cat missing.txt || for i in a; do printf \"%d\" x; exit; done",
            1,
        ),
        (
            "cat missing.txt || for i in a; do printf \"%q\" x; exit; done",
            1,
        ),
        ("cat missing.txt || for i in a; do printf; exit; done", 2),
        (
            "cat missing.txt || for i in a; do echo hi > /etc/nope; exit; done",
            1,
        ),
        (
            "IFS=0; cat missing.txt || for i in a; do X=0; exit $X; done",
            2,
        ),
    ] {
        let o = Command::new(kapsel())
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("KAPSEL_HOME", dir.path().join("home"))
            .args(["-c", script])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!err.contains("KS-R001"), "{script:?}: {err}");
        assert_eq!(o.status.code(), Some(want), "{script:?}: {err}");
    }
    // The value of an unquoted `$X` splits on an IFS the run inherits too.
    let o = Command::new(kapsel())
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("KAPSEL_HOME", dir.path().join("home"))
        .env("IFS", "0")
        .args(["-c", "cat missing.txt || for i in a; do X=0; exit $X; done"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}

// ---- the allowlist and its witnesses ---------------------------------------------

/// A construct that is 0 in the search's environments but can fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tag {
    /// `echo`, `printf`, `date`, `seq` with a non-empty range, `export` with
    /// no operand (`-p` too), `pwd`: they write to standard output and fail
    /// when the write fails (B3).
    Writes,
    /// `pwd`, `cd .`: they fail when the working directory is gone.
    CwdGone,
    /// A redirect to `out.txt` (`> out.txt`, `X=1 > out.txt`): it fails when
    /// the file cannot be created.
    FileRedirect,
    /// An unquoted `$V` among the operands of `test` / `[`: the number of
    /// words is the run's (KS-R013 warns); it fails for some value of `V`.
    UnquotedInTest,
    /// A trim (`${V%x}`, `${V#x}`): it exits 2 when the value is long enough
    /// to pass the host's `TRIM_BUDGET` (REQ-KS-029, model entry M27).
    Trim,
}

/// The environment in which a tagged construct fails.
#[derive(Debug, Clone, Copy)]
enum Witness {
    /// Standard output is a pipe whose reading end is closed.
    BrokenPipe,
    /// The script first enters a directory and removes it.
    CwdGone,
    /// `out.txt` is a directory.
    OutTxtIsADirectory,
    /// `V`, `W` and `X` take each of these values (one run each).
    Values(&'static [&'static str]),
    /// `V`, `W` and `X` are 6,000 characters long.
    LongValue,
}

const ALLOWLIST: &[(Tag, Witness)] = &[
    (Tag::Writes, Witness::BrokenPipe),
    (Tag::CwdGone, Witness::CwdGone),
    (Tag::FileRedirect, Witness::OutTxtIsADirectory),
    (
        Tag::UnquotedInTest,
        Witness::Values(&[
            "", "x", "y", "1", "256", "-n x", "x -o", "( x", "x )", "! x", "-e", "=",
        ]),
    ),
    (Tag::Trim, Witness::LongValue),
];

fn witness(t: Tag) -> Witness {
    ALLOWLIST.iter().find(|(a, _)| *a == t).unwrap().1
}

/// The scratch environments: cwd contents and environment variables.
struct Env {
    files: &'static [(&'static str, &'static str)],
    dirs: &'static [&'static str],
    vars: &'static [(&'static str, &'static str)],
}

fn leak_env(
    files: Vec<(&'static str, &'static str)>,
    dirs: Vec<&'static str>,
    vars: Vec<(&'static str, &'static str)>,
) -> Env {
    Env {
        files: Box::leak(files.into_boxed_slice()),
        dirs: Box::leak(dirs.into_boxed_slice()),
        vars: Box::leak(vars.into_boxed_slice()),
    }
}

/// The plain environments every planned right-hand side runs in, in order
/// until one fails.
fn base_envs() -> Vec<Env> {
    let (all_f, all_d) = numbered(|_| true);
    let (odd_f, odd_d) = numbered(|n| n % 2 == 1);
    vec![
        // Empty directory, no variables beyond PATH and KAPSEL_HOME.
        leak_env(vec![], vec![], vec![]),
        // Files (even `nofile`) and directories; variables set to plain
        // values.
        leak_env(
            [vec![("a", "a\nx\n"), ("f", ""), ("nofile", "")], all_f].concat(),
            [vec!["d", "x"], all_d].concat(),
            vec![("V", "o"), ("W", ""), ("X", "x"), ("HOME", "/"), ("L", "a")],
        ),
        // No `a`, a regular file `d` instead of a directory, half the
        // numbered files; a variable that splits into two words and
        // operator-like values.
        leak_env(
            [vec![("d", "")], odd_f].concat(),
            [vec!["b"], odd_d].concat(),
            vec![
                ("V", "x y"),
                ("W", "o"),
                ("Y", "-o"),
                ("Z", "!"),
                ("X", "-o"),
            ],
        ),
    ]
}

/// The values the confirmation environments give `V`, `X` and the file `a`:
/// every operator-like value a test can trip on, the empty string, a value
/// that splits into two words, one that splits into a name that is not
/// valid, numbers.
const POOL: &[&str] = &[
    "", "n", "0", "!", "(", ")", "=", "!=", "-o", "-a", "-n", "-z", "-e", "]", "<", ">", "y", "1",
    "-256", "x y", "1 =x", "-",
];

/// Files named like operators, for file tests on them (`test -e -o`).
const OP_FILES: &[&str] = &[
    "-o", "-n", "-z", "-e", "-f", "=", "!", "(", "y", "f", "nofile", "1", "0", "+0", "256", "-256",
    " 0",
];
const OP_DIRS: &[&str] = &["d", ">", "<", "x", "-d"];

/// More environments for a right-hand side that exits 0 in all of the plain environments,
/// before it counts: one per value of `POOL` (as `V` and `X`; `W` and the
/// contents of `a` take the next value), with files and directories named like operators. They run only
/// for the few right-hand sides that are 0 everywhere else, and stop at the
/// first that fails.
fn confirm_envs() -> Vec<Env> {
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    // The numbered files by each bit of their number, and the complement:
    // any two of them exist and are missing apart in one of these.
    let mut out: Vec<Env> = (0..3)
        .flat_map(|b| [(b, true), (b, false)])
        .map(|(b, set)| {
            let (f, d) = numbered(|n| ((n >> b) & 1 == 1) == set);
            leak_env(f, d, vec![("L", "a"), ("V", "v"), ("W", "w"), ("X", "x")])
        })
        .collect();
    out.extend(POOL.iter().enumerate().map(|(i, v)| {
        let w = POOL[(i + 1) % POOL.len()];
        let mut files: Vec<(&'static str, &'static str)> = vec![("a", leak(format!("{w}\n")))];
        // Every other environment has the operator-named files.
        if i % 2 == 0 {
            files.extend(OP_FILES.iter().map(|f| (*f, "")));
        }
        let dirs: &'static [&'static str] = if i % 2 == 1 { OP_DIRS } else { &[] };
        Env {
            files: Box::leak(files.into_boxed_slice()),
            dirs,
            vars: Box::leak(
                vec![
                    ("V", *v),
                    ("X", *v),
                    ("W", POOL[(i + 1) % POOL.len()]),
                    ("L", "a"),
                    ("N", "3"),
                ]
                .into_boxed_slice(),
            ),
        }
    }));
    out
}

/// Runs `script` in a fresh directory for `env`, changed by the witnesses
/// `ws` (all of them at once). None on a timeout.
fn run_in(script: &str, env: &Env, ws: &[Witness], root: &Path, n: usize) -> Option<i32> {
    let cwd = root.join(format!("r{n}"));
    std::fs::create_dir_all(&cwd).unwrap();
    let cwd = cwd.canonicalize().unwrap();
    for (f, text) in env.files {
        std::fs::write(cwd.join(f), text).unwrap();
    }
    for d in env.dirs {
        std::fs::create_dir_all(cwd.join(d)).unwrap();
    }
    let mut script = script.to_string();
    let mut values: &[&str] = &[];
    let mut broken = false;
    let mut long = false;
    for w in ws {
        match w {
            Witness::BrokenPipe => broken = true,
            Witness::CwdGone => {
                // `rm` never removes the working directory, so it goes by
                // `mv`: the old path no longer exists.
                script = format!(
                    "mkdir zz_gone && cd zz_gone && mv {c}/zz_gone {c}/zz_moved\n{script}",
                    c = cwd.display()
                );
            }
            Witness::OutTxtIsADirectory => std::fs::create_dir_all(cwd.join("out.txt")).unwrap(),
            Witness::Values(v) => values = v,
            Witness::LongValue => long = true,
        }
    }
    let runs: Vec<Option<&str>> = if values.is_empty() {
        vec![None]
    } else {
        values.iter().map(|v| Some(*v)).collect()
    };
    let mut code = Some(0);
    for v in runs {
        let mut cmd = Command::new(kapsel());
        cmd.current_dir(&cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("KAPSEL_HOME", root.join("home"))
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        for (k, val) in env.vars {
            cmd.env(k, val);
        }
        if let Some(v) = v {
            cmd.env("V", v).env("W", v).env("X", v);
        }
        if long {
            let v = "a".repeat(6000);
            cmd.env("V", &v).env("W", &v).env("X", &v);
        }
        if broken {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            cmd.stdout(writer);
        } else {
            cmd.stdout(Stdio::null());
        }
        let mut child = cmd.spawn().unwrap();
        drop(cmd);
        let start = Instant::now();
        code = loop {
            if let Some(st) = child.try_wait().unwrap() {
                break st.code();
            }
            if start.elapsed() > Duration::from_secs(10) {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        if code != Some(0) {
            break;
        }
    }
    let _ = std::fs::remove_dir_all(&cwd);
    code
}

/// Each allowlist entry fails in its witness environment: the canonical
/// constructs, after `cat missing.txt ||`, through the binary. An entry
/// without a construct here that fails would be removed (its constructs
/// would then have to be refused).
#[test]
fn every_allowlist_entry_fails_in_its_witness_environment() {
    let root = tempfile::tempdir().unwrap();
    let base = base_envs();
    let cases: &[(Tag, &[&str])] = &[
        (
            Tag::Writes,
            &[
                "echo x",
                "printf x",
                "date",
                "date +%Y",
                "seq 1",
                "seq -w 1",
                "seq -s , 1 2",
                "printf '%s\\n' x",
                "export",
                "export -p",
                "export -p -p",
                "pwd",
                // REQ-KS-029: refused by v0.3.0, near misses since.
                "for i in a; do echo hi; exit; done",
                "for i in a; do printf '%s\\n' x; exit; done",
            ],
        ),
        (Tag::CwdGone, &["pwd", "cd ."]),
        (Tag::Trim, &["true \"${V%x}\"", "X=${V#x}"]),
        (
            Tag::FileRedirect,
            &[
                "> out.txt",
                ": > out.txt",
                "X=1 > out.txt",
                "export X > out.txt",
            ],
        ),
        (
            Tag::UnquotedInTest,
            &["! [ $V ]", "[ $X = y ]", "! [ $X = y ]"],
        ),
    ];
    for (n, (tag, rhss)) in cases.iter().enumerate() {
        assert!(ALLOWLIST.iter().any(|(t, _)| t == tag));
        for (k, rhs) in rhss.iter().enumerate() {
            let src = format!("cat missing.txt || {rhs}\n");
            // In the plain environments it is 0 (that is why it is listed) ...
            let plain = run_in(&src, &base[0], &[], root.path(), n * 100 + k);
            // ... and in its witness environment it fails.
            let w = run_in(
                &src,
                &base[0],
                &[witness(*tag)],
                root.path(),
                n * 100 + k + 50,
            );
            assert_ne!(
                w,
                Some(0),
                "{tag:?}: {rhs:?} does not fail in {:?}",
                witness(*tag)
            );
            assert!(w.is_some(), "{tag:?}: {rhs:?} timed out");
            if *tag != Tag::UnquotedInTest {
                assert_eq!(plain, Some(0), "{tag:?}: {rhs:?} fails without its witness");
            }
        }
    }
}

// ---- the generated search ---------------------------------------------------------

/// xorshift64*, fixed seed: the same shapes on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.below(v.len())]
    }
    fn chance(&mut self, pct: usize) -> bool {
        self.below(100) < pct
    }
}

/// Words for `test`, `[`, `true`: literals, operators, quoting variants and
/// expansions with and without literal text, on either side of `-o`.
const WORDS: &[&str] = &[
    "x",
    "y",
    "1",
    "0",
    "''",
    "\"\"",
    "a",
    "b",
    "d",
    "nofile",
    "-n",
    "-z",
    "-e",
    "-f",
    "-d",
    "!",
    "'('",
    "')'",
    "=",
    "!=",
    "-o",
    "-o",
    "-a",
    "-eq",
    "-gt",
    "'<'",
    "'>'",
    "256",
    "-256",
    "+0",
    "\" 0\"",
    "'x'",
    "\"$V\"",
    "\"$V\"",
    "\"x$V\"",
    "\"a$V\"",
    "x\"$V\"",
    "\"$V$V\"",
    "\"$X\"",
    "\"x$(false)\"",
    "x\"$(true)\"",
    "\"$(cat a)\"",
    "\"$(true)\"",
    "$(false)",
    "\"$(false)x\"",
    "\"-$V\"",
    "\"!$V\"",
];

/// Operands of `exit`: numbers, silent substitutions next to digits, and
/// words that expand to nothing.
const EXIT_OPS: &[&str] = &[
    "0",
    "1",
    "256",
    "-256",
    "+0",
    "\" 0\"",
    "x",
    "0\"$(true)\"",
    "\"$(true)0\"",
    "0$(true)",
    "1$(true)",
    "$(true)",
    "$(false)",
    "\"$(true)\"",
    "$X",
    "$N",
    "\"$(cat a)\"",
];

const EXPORT_OPS: &[&str] = &[
    "X",
    "X=1",
    "Y=a",
    "1bad",
    "X=$(false)",
    "X=\"$V\"",
    "X=$V",
    "X=$(true)",
    "_Z=",
    "X=\"x$(false)\"",
    "-p",
    "--",
    "-q",
];

const ASSIGNS: &[&str] = &[
    "X=1",
    "X=",
    "Y=",
    "X=$V",
    "X=\"$(true)\"",
    "X=$(false)",
    "X=$(cat a)",
    "Y=\"x$(false)\"",
    "Z='a b'",
];

/// Redirects for assignments and `export`: ones that cannot fail, and a
/// file that can.
const REDIRS: &[&str] = &[" 2>&1", " >&2", " <<EOF", " > /dev/null", " > out.txt"];

/// Commands that can fail for real (their status depends on the environment).
/// Each occurrence names its own file or directory (`#` becomes 0..7), so
/// two of them in one right-hand side fail independently: the environments
/// create the files by the bits of their number. They write nothing to
/// standard output, so the broken-pipe witness fails only the constructs
/// that earned it.
const FAILABLE: &[&str] = &[
    "cat a# > /dev/null",
    "cat nofile",
    "ls nofile",
    "ls d# > /dev/null",
    "grep -q x a#",
    "test -e a#",
    "[ -f a# ]",
    "head -n 1 a# > /dev/null",
];

/// The numbered files `a0`..`a7` (content `x`) and directories `d0`..`d7`
/// whose number passes `keep`.
fn numbered(
    keep: impl Fn(usize) -> bool,
) -> (Vec<(&'static str, &'static str)>, Vec<&'static str>) {
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let files = (0..8)
        .filter(|n| keep(*n))
        .map(|n| (leak(format!("a{n}")), "x\n"))
        .collect();
    let dirs = (0..8)
        .filter(|n| keep(*n))
        .map(|n| leak(format!("d{n}")))
        .collect();
    (files, dirs)
}

/// Built-ins with literal operands: the ones on the list (0, refused) and
/// near misses, with the construct each carries.
const BUILTINS: &[(&str, &[Tag])] = &[
    ("sleep 0", &[]),
    ("seq 1 0", &[]),
    ("seq 0", &[]),
    ("seq 1", &[Tag::Writes]),
    ("seq 0 x", &[]),
    // Flags as the host's `seq` reads them (fourth review).
    ("seq -- 2 1", &[]),
    ("seq -w 1 0", &[]),
    ("seq -s , 1 0", &[]),
    ("seq -s: 3 1", &[]),
    ("seq -w 1", &[Tag::Writes]),
    ("seq -s , 1 2", &[Tag::Writes]),
    ("seq -q 1 0", &[]),
    // `printf` whose format or operands fail, a redirect that fails (fourth
    // review: each counted as 0 before a bare `exit`).
    ("printf %q x", &[]),
    ("printf", &[]),
    ("printf '%s\\n' x", &[Tag::Writes]),
    ("echo x > out.txt", &[Tag::Writes, Tag::FileRedirect]),
    ("date", &[Tag::Writes]),
    ("date +%Y", &[Tag::Writes]),
    ("echo x", &[Tag::Writes]),
    ("printf x", &[Tag::Writes]),
    ("export", &[Tag::Writes]),
    ("export -p", &[Tag::Writes]),
    ("pwd", &[Tag::Writes, Tag::CwdGone]),
    ("cd .", &[Tag::CwdGone]),
    ("> out.txt", &[Tag::FileRedirect]),
    (": > out.txt", &[Tag::FileRedirect]),
];

/// Loop conditions whose outcome the check stage decides, or that exit; the
/// body of such a loop never runs forever.
const WHILE_COND: &[&str] = &[
    "false",
    "! :",
    "test ''",
    "test x = y",
    "[ -z x ]",
    "exit 0",
    "exit 1",
    "exit -256",
    "test \"x$V\" = y",
    "[ \"x$V\"",
];
const UNTIL_COND: &[&str] = &[
    "true",
    ":",
    "X=1",
    "test x",
    "[ x -o '' ]",
    "export X",
    "exit 0",
    "exit 3",
    "test x -o \"$V\"",
    "! [ \"x$V\"",
];

/// The last command of the body of a loop whose condition never stops it
/// (`while true`, `until false`): an `exit` that certainly exits, so the
/// loop ends (fourth review: such a loop nested in another was missed).
const ENDLESS_EXIT: &[&str] = &["exit 0", "exit 3", "exit", "exit 256", "exit -256"];

/// Loop items use `$L`, not the `$V` of the tests, so a loop that runs
/// does not tell a test in its body what `$V` is.
const FOR_ITEMS: &[&str] = &["a", "b", "$L", "\"$L\"", "$(false)", "\"\"", "$L $L"];

/// Tags of a near miss from the list, by what it runs.
fn tags_of_example(s: &str) -> Vec<Tag> {
    let mut t = Vec::new();
    if s.contains("out.txt") {
        t.push(Tag::FileRedirect);
    }
    let first = s.split_whitespace().next().unwrap_or("");
    let listing = matches!(s, "export" | "export -p" | "export -p -p");
    // `echo` / `printf` anywhere (REQ-KS-029: `for i in a; do echo hi;
    // exit; done` is a near miss: the bare `exit` passes a write error on).
    let writes_inside = s
        .split(|c: char| c.is_whitespace() || c == ';')
        .any(|w| w == "echo" || w == "printf");
    if matches!(first, "echo" | "printf" | "date" | "pwd" | "seq") || listing || writes_inside {
        t.push(Tag::Writes);
    }
    if s.split(' ').any(|w| w == "$V" || w == "$X") && (first == "[" || first == "test") {
        t.push(Tag::UnquotedInTest);
    }
    if ["${V%", "${V#", "${X%", "${X#"]
        .iter()
        .any(|p| s.contains(p))
    {
        t.push(Tag::Trim);
    }
    t
}

/// Infinite loops are legal but cannot be run: the near misses that loop
/// forever in some environment are left out of the search.
fn runs_forever(s: &str) -> bool {
    s.starts_with("while ") && !s.contains("exit")
}

struct Gen {
    rng: Rng,
    tags: BTreeSet<Tag>,
    heredocs: usize,
    failables: usize,
    examples: Vec<&'static str>,
}

impl Gen {
    fn words(&mut self, max: usize) -> String {
        let n = self.rng.below(max + 1);
        let w: Vec<&str> = (0..n).map(|_| self.rng.pick(WORDS)).collect();
        w.join(" ")
    }

    /// Operands of `test` / `[`. An unquoted `$V` among them splits into any
    /// number of words, so the check stage does not fold the test (KS-R013
    /// warns instead).
    fn test_words(&mut self) -> String {
        let w = self.words(4);
        if w.split(' ').any(|x| x == "$V") {
            self.tags.insert(Tag::UnquotedInTest);
        }
        w
    }

    fn join(head: &str, rest: String) -> String {
        if rest.is_empty() {
            head.to_string()
        } else {
            format!("{head} {rest}")
        }
    }

    fn redirect(&mut self) -> &'static str {
        if !self.rng.chance(35) {
            return "";
        }
        let r = self.rng.pick(REDIRS);
        if r == " <<EOF" {
            self.heredocs += 1;
        }
        if r.contains("out.txt") {
            self.tags.insert(Tag::FileRedirect);
        }
        r
    }

    /// One simple command. Its expansions use `$V` or `$W`, picked per
    /// command, and the environments give the two different values, so two
    /// commands of one right-hand side do not decide each other through a
    /// shared variable.
    fn simple(&mut self) -> String {
        let s = self.simple_v();
        if self.rng.chance(50) {
            s.replace("$V", "$W")
        } else {
            s
        }
    }

    fn simple_v(&mut self) -> String {
        match self.rng.below(100) {
            0..=5 => {
                let w = self.words(1);
                Self::join(self.rng.pick(&["true", ":"]), w)
            }
            6..=8 => "false".into(),
            9..=22 => {
                let n = self.rng.below(3);
                let ops: Vec<&str> = (0..n.min(1)).map(|_| self.rng.pick(EXIT_OPS)).collect();
                let w = if n == 2 {
                    "1 2".to_string()
                } else {
                    ops.join(" ")
                };
                Self::join("exit", w)
            }
            23..=38 => {
                let w = self.test_words();
                Self::join("test", w)
            }
            39..=50 => format!("[ {} ]", self.test_words()).replace("[  ]", "[ ]"),
            51..=58 => {
                let n = 1 + self.rng.below(2);
                let ops: Vec<&str> = (0..n).map(|_| self.rng.pick(EXPORT_OPS)).collect();
                let ops = ops.join(" ");
                // `export -p`, `export -- -p`: a listing writes.
                if ops.split(' ').all(|o| o.starts_with('-')) && !ops.contains("-q") {
                    self.tags.insert(Tag::Writes);
                }
                // A listing gets no redirect: on `/dev/null` it could not fail.
                let listing = ops.split(' ').all(|o| o.starts_with('-'));
                let r = if listing { "" } else { self.redirect() };
                format!("export {ops}{r}")
            }
            59..=70 => {
                let n = 1 + self.rng.below(2);
                let a: Vec<&str> = (0..n).map(|_| self.rng.pick(ASSIGNS)).collect();
                let r = self.redirect();
                format!("{}{r}", a.join(" "))
            }
            71..=79 => {
                let n = self.failables % 8;
                self.failables += 1;
                self.rng.pick(FAILABLE).replace('#', &n.to_string())
            }
            80..=87 => {
                let (text, tags) = BUILTINS[self.rng.below(BUILTINS.len())];
                self.tags.extend(tags.iter().copied());
                text.into()
            }
            _ => {
                let e = self.examples[self.rng.below(self.examples.len())];
                self.tags.extend(tags_of_example(e));
                self.heredocs += e.matches("<<EOF").count();
                // The heredoc's body lines go after the whole right-hand side.
                e.replace("\nx\nEOF", "")
            }
        }
    }

    fn command(&mut self, depth: usize) -> String {
        if depth == 0 || !self.rng.chance(30) {
            return self.simple();
        }
        match self.rng.below(4) {
            3 => {
                let head = self
                    .rng
                    .pick(&["while true", "while :", "until false", "until ! :"]);
                let body = self.list(depth - 1);
                let end = self.rng.pick(ENDLESS_EXIT);
                format!("{head}; do {body}; {end}; done")
            }
            0 => {
                let n = self.rng.below(3);
                let items: Vec<&str> = (0..n).map(|_| self.rng.pick(FOR_ITEMS)).collect();
                let items = items.join(" ");
                let body = self.list(depth - 1);
                if items.is_empty() {
                    format!("for i in; do {body}; done")
                } else {
                    format!("for i in {items}; do {body}; done")
                }
            }
            1 => {
                let c = self.rng.pick(WHILE_COND);
                let body = self.list(depth - 1);
                format!("while {c}; do {body}; done")
            }
            _ => {
                let c = self.rng.pick(UNTIL_COND);
                let body = self.list(depth - 1);
                format!("until {c}; do {body}; done")
            }
        }
    }

    fn pipeline(&mut self, depth: usize) -> String {
        let neg = self.rng.chance(15);
        let mut p = self.command(depth);
        if self.rng.chance(15) {
            p = format!("{} | {p}", self.command(depth));
        }
        if neg { format!("! {p}") } else { p }
    }

    /// A loop body: one to three items separated by `;`.
    fn list(&mut self, depth: usize) -> String {
        let n = 1 + self.rng.below(3);
        (0..n)
            .map(|_| self.and_or(depth))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn and_or(&mut self, depth: usize) -> String {
        let p = self.pipeline(depth);
        if self.rng.chance(15) {
            let op = self.rng.pick(&["&&", "||"]);
            format!("{p} {op} {}", self.pipeline(depth))
        } else {
            p
        }
    }

    /// One right-hand side: an and-or list (no top-level `;`, which would end
    /// the `||`), loops nested up to four deep, heredoc bodies after it.
    fn rhs(&mut self) -> (String, BTreeSet<Tag>) {
        self.tags.clear();
        self.heredocs = 0;
        self.failables = 0;
        let mut s = self.and_or(4);
        for _ in 0..self.heredocs {
            s.push_str("\nx\nEOF");
        }
        (s, std::mem::take(&mut self.tags))
    }
}

/// How deep the loops of a right-hand side nest (`do` ... `done`).
fn nesting(rhs: &str) -> usize {
    let (mut d, mut max) = (0usize, 0usize);
    for w in rhs.split(|c: char| c.is_whitespace() || c == ';') {
        match w {
            "do" => {
                d += 1;
                max = max.max(d);
            }
            "done" => d = d.saturating_sub(1),
            _ => {}
        }
    }
    max
}

const SHAPES: usize = 2300;

fn check_plan(src: &str) -> Option<kapsel_plan::Plan> {
    match kapsel_check::check(src, &kapsel_syntax::parse(src).ok()?) {
        CheckOutcome::Plan(p) => Some(p),
        CheckOutcome::Refused(_) => None,
    }
}

#[test]
fn generated_rhs_with_a_plan_can_fail_somewhere() {
    let start = Instant::now();
    let examples: Vec<&'static str> = FORMS
        .iter()
        .flat_map(|f| f.refused.iter().chain(f.kept.iter()).copied())
        .filter(|e| !runs_forever(e))
        .collect();
    let mut g = Gen {
        rng: Rng(0x5eed_0fca_95e1),
        tags: BTreeSet::new(),
        heredocs: 0,
        failables: 0,
        examples,
    };
    let mut shapes: BTreeMap<String, BTreeSet<Tag>> = BTreeMap::new();
    let mut attempts = 0;
    while shapes.len() < SHAPES && attempts < SHAPES * 20 {
        attempts += 1;
        let (s, tags) = g.rhs();
        shapes.entry(s).or_insert(tags);
    }
    assert_eq!(shapes.len(), SHAPES, "the grammar yields enough shapes");

    // The check stage, in process: which right-hand sides get a plan.
    let mut planned = Vec::new();
    let mut refused = 0;
    let mut deepest = 0;
    for (rhs, tags) in &shapes {
        deepest = deepest.max(nesting(rhs));
        let src = format!("cat missing.txt || {rhs}\n");
        if let Some(plan) = check_plan(&src) {
            let mut tags = tags.clone();
            // The KS-R013 entry holds only where the plan carries the warning.
            if !plan.warnings.iter().any(|f| f.rule == "KS-R013") {
                tags.remove(&Tag::UnquotedInTest);
            }
            planned.push((src, rhs.clone(), tags));
        } else {
            refused += 1;
        }
    }

    // The binary, in parallel: a planned right-hand side must exit non-zero
    // in at least one environment (stop at the first); if it does not, in
    // the witness environment of one of its constructs.
    let root = tempfile::tempdir().unwrap();
    let next = AtomicUsize::new(0);
    let runs = AtomicUsize::new(0);
    let confirmed = AtomicUsize::new(0);
    let timeouts = Mutex::new(Vec::new());
    let always_zero = Mutex::new(Vec::new());
    let excused: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());
    let confirm = confirm_envs();
    let confirm = &confirm;
    let base = base_envs();
    let base = &base;
    let workers = std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .clamp(1, 4);
    std::thread::scope(|s| {
        for w in 0..workers {
            let (planned, next, runs, confirmed, timeouts, always_zero, excused) = (
                &planned,
                &next,
                &runs,
                &confirmed,
                &timeouts,
                &always_zero,
                &excused,
            );
            let home = root.path().join(format!("w{w}"));
            s.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((src, rhs, tags)) = planned.get(i) else {
                        break;
                    };
                    let mut zero_everywhere = true;
                    for (e, env) in base.iter().chain(confirm.iter()).enumerate() {
                        if e == base.len() {
                            confirmed.fetch_add(1, Ordering::Relaxed);
                        }
                        let n = runs.fetch_add(1, Ordering::Relaxed);
                        match run_in(src, env, &[], &home, n) {
                            Some(0) => {}
                            Some(_) => {
                                zero_everywhere = false;
                                break;
                            }
                            None => {
                                timeouts.lock().unwrap().push(format!("{rhs} (env {e})"));
                                zero_everywhere = false;
                                break;
                            }
                        }
                    }
                    if !zero_everywhere {
                        continue;
                    }
                    // Excused only by a construct that fails in its witness
                    // environment and takes the right-hand side with it.
                    // Each construct's witness alone, then all of them at once
                    // (two constructs may each hold the other's failure back),
                    // in each plain environment so the witness is the only
                    // change. The cwd witness needs the script to stay planned.
                    let cwd_ok =
                        check_plan(&format!("mkdir zz_gone && cd zz_gone\n{src}")).is_some();
                    let mut trials: Vec<(String, Vec<Witness>)> = tags
                        .iter()
                        .filter(|t| **t != Tag::CwdGone || cwd_ok)
                        .map(|t| (format!("{t:?}"), vec![witness(*t)]))
                        .collect();
                    if trials.len() > 1 {
                        let all: Vec<Witness> =
                            trials.iter().flat_map(|(_, w)| w.clone()).collect();
                        trials.push(("all of them".to_string(), all));
                    }
                    let mut by = None;
                    // Plain environments first; the confirmation ones only when
                    // those do not show it (a failure may need a value too).
                    let passes: [&[Env]; 2] = [base, confirm];
                    'trials: for envs in passes {
                        for (name, ws) in &trials {
                            for env in envs {
                                let n = runs.fetch_add(1, Ordering::Relaxed);
                                if let Some(c) = run_in(src, env, ws, &home, n)
                                    && c != 0
                                {
                                    by = Some(name.clone());
                                    break 'trials;
                                }
                            }
                        }
                    }
                    match by {
                        Some(t) => *excused.lock().unwrap().entry(t).or_insert(0) += 1,
                        None => always_zero
                            .lock()
                            .unwrap()
                            .push(format!("{rhs:?}   (constructs: {tags:?})")),
                    }
                }
            });
        }
    });

    let bypasses = always_zero.into_inner().unwrap();
    let excused = excused.into_inner().unwrap();
    let timeouts = timeouts.into_inner().unwrap();
    eprintln!(
        "r001 search: {} shapes ({attempts} drawn, loops up to {deepest} deep), {refused} \
         refused, {} planned, {} runs, {} reached the confirmation environments, \
         {} always 0 and excused by a witness ({excused:?}), {} bypasses, {} timeouts, {:.1?}",
        shapes.len(),
        planned.len(),
        runs.load(Ordering::Relaxed),
        confirmed.load(Ordering::Relaxed),
        excused.values().sum::<usize>(),
        bypasses.len(),
        timeouts.len(),
        start.elapsed()
    );
    assert_eq!(
        ALLOWLIST.len(),
        5,
        "the allowlist is counted; extend it on purpose, with a witness"
    );
    assert!(deepest >= 4, "the grammar nests loops four deep");
    assert!(timeouts.is_empty(), "runs that timed out: {timeouts:#?}");
    assert!(
        bypasses.is_empty(),
        "{} right-hand sides got a plan and exit 0 in every environment, also in the witness \
         environment of each construct they use:\n{}",
        bypasses.len(),
        bypasses.join("\n")
    );
}
