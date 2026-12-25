//! The third independent review of v0.3.0, through the binary: write errors
//! fail a built-in (B3), `pwd` and `cd .` fail when the working directory is
//! gone, an empty path names no file (B5), `X=$(false) > f` is 1 (KC-R23,
//! POSIX 2.9.1), `--grants-from-plan` refuses a grant that a symlink takes
//! outside the current directory, arguments are escaped in error lines, and
//! input that is not UTF-8 is refused with a message instead of a panic or a
//! silent exit 0.

use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};

fn kapsel() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin("kapsel"))
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_in(dir: &std::path::Path, script: &str) -> Out {
    let o = kapsel()
        .current_dir(dir)
        .env("KAPSEL_HOME", dir.join(".kapsel-home"))
        .args(["-c", script])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Out {
        code: o.status.code(),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

/// Runs `script` with standard output on a pipe whose reading end is
/// already closed: every write fails with EPIPE.
fn run_broken_pipe(dir: &std::path::Path, script: &str) -> Out {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let o = kapsel()
        .current_dir(dir)
        .env("KAPSEL_HOME", dir.join(".kapsel-home"))
        .args(["-c", script])
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    Out {
        code: o.status.code(),
        stdout: String::new(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

// ---- B3: write errors ------------------------------------------------------

/// Mutation: ignore the error in `Ctx::put` again (`let _ =
/// self.out.write_all(bytes)`): every built-in exits 0.
#[test]
fn a_write_error_on_stdout_fails_the_builtin() {
    let dir = tempfile::tempdir().unwrap();
    for (script, name) in [
        ("echo x", "echo"),
        ("printf x", "printf"),
        ("seq 1 3", "seq"),
        ("date", "date"),
        ("pwd", "pwd"),
        ("export", "export"),
        ("export -p", "export"),
        ("cat a", "cat"),
    ] {
        std::fs::write(dir.path().join("a"), "a\n").unwrap();
        let o = run_broken_pipe(dir.path(), script);
        assert_eq!(o.code, Some(1), "{script}: {}", o.stderr);
        assert!(
            o.stderr
                .contains(&format!("{name}: write error: Broken pipe")),
            "{script}: {}",
            o.stderr
        );
    }
}

/// A closed stdout (`kapsel ... >&-`) is not observable: the Rust runtime
/// reopens a closed fd 0, 1 or 2 on /dev/null before `main`, so the writes
/// go to /dev/null and succeed, as `> /dev/null` does. Pinned here so a
/// change in that behaviour is seen.
#[test]
fn a_closed_stdout_behaves_as_dev_null() {
    let dir = tempfile::tempdir().unwrap();
    let o = Command::new("/bin/sh")
        .current_dir(dir.path())
        .env("KAPSEL_HOME", dir.path().join(".kapsel-home"))
        .env("K", assert_cmd::cargo::cargo_bin("kapsel"))
        .args(["-c", "\"$K\" -c 'echo x' >&-; echo \"status $?\" >&2"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("status 0"), "{err}");
}

// ---- pwd and cd . with the working directory gone ------------------------------

/// Mutation: drop the metadata check in `pwd`: it prints the removed path
/// and exits 0.
#[test]
fn pwd_and_cd_dot_fail_when_the_working_directory_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    // `rm` never removes the working directory, so it goes by `mv`.
    let gone = format!(
        "mkdir sub && cd sub && mv {r}/sub {r}/moved",
        r = root.to_str().unwrap()
    );
    let o = run_in(&root, &format!("{gone} && pwd"));
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(
        o.stderr
            .contains("pwd: cannot access the working directory"),
        "{}",
        o.stderr
    );
    let o = run_in(&root, &format!("{gone} && cd ."));
    assert_eq!(o.code, Some(1), "{}", o.stderr);
}

// ---- B5: an empty path ------------------------------------------------------------

/// Mutation: drop the empty-operand case in `Ctx::rpath`: `ls ""` lists the
/// current directory and exits 0. (The `test` forms are in the dash corpus,
/// `038-empty-path.sh`, and in `kapsel_plan::sem`'s tests.)
#[test]
fn an_empty_path_names_no_file() {
    let dir = tempfile::tempdir().unwrap();
    for (script, code) in [
        ("test -e \"\"", 1),
        ("test -d \"$UNSET\"", 1),
        ("ls \"\"", 2),
        ("cat \"\"", 1),
        ("cat < \"\"", 1),
        ("cd \"\"", 0),
    ] {
        let o = run_in(dir.path(), script);
        assert_eq!(o.code, Some(code), "{script}: {}", o.stderr);
        if code != 0 && !script.starts_with("test") {
            assert!(
                o.stderr.contains("'': No such file or directory"),
                "{script}: {}",
                o.stderr
            );
        }
    }
}

// ---- KC-R23 --------------------------------------------------------------------

/// Mutation: drop the capture-status `if` after the `:` call in
/// `emit_assign_redirect`: `X=$(false) > f` is 0 again (the validator and
/// the KC-R23 proof fail too).
#[test]
fn assign_with_redirect_takes_the_last_substitution_status() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("d")).unwrap();
    for (script, want) in [
        ("X=$(false) > f; echo $?", "1\n"),
        ("X=$(true) > f; echo $?", "0\n"),
        ("X=$(false) 2>&1; echo $?", "1\n"),
        ("X=$(true) Y=$(false) > f; echo $?", "1\n"),
        ("X=$(false) Y=$(true) > f; echo $?", "0\n"),
        // An empty `$()` runs nothing: the status of the command before it
        // does not come through, and an earlier `$(...)`'s stays.
        ("test -f no; X=$() > f; echo $?", "0\n"),
        ("test -f no; X=$() > f && echo ran", "ran\n"),
        ("X=$(false)$() > f; echo $?", "1\n"),
        ("X=$(false) Y=$() > f; echo $?", "1\n"),
        // A failed redirect wins.
        ("X=$(true) > d; echo $?", "1\n"),
        ("X=1 > f; echo $?", "0\n"),
    ] {
        let o = run_in(dir.path(), script);
        assert_eq!(o.stdout, want, "{script}: {}", o.stderr);
    }
}

// ---- --grants-from-plan and symlinks ------------------------------------------------

/// Mutation: drop the physical check in `plan_grants`: the symlinked grant
/// is granted and `cat` reads the file outside.
#[test]
fn grants_from_plan_refuses_a_grant_a_symlink_takes_outside() {
    let top = tempfile::tempdir().unwrap();
    let outside = top.path().join("outside");
    let cwd = top.path().join("work");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(outside.join("secret"), "s\n").unwrap();
    std::os::unix::fs::symlink("../outside", cwd.join("link")).unwrap();
    std::os::unix::fs::symlink("../outside/secret", cwd.join("f")).unwrap();
    for script in ["cat link/secret", "cat f", "echo x > link/new"] {
        let o = kapsel()
            .current_dir(&cwd)
            .env("KAPSEL_HOME", top.path().join("home"))
            .env("KAPSEL_TESTING", "1")
            .args(["--grants-from-plan", "-c", script])
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(78), "{script}: {err}");
        assert!(
            err.contains("resolves outside the current directory"),
            "{script}: {err}"
        );
        assert!(o.stdout.is_empty(), "{script}: read outside");
    }
    assert!(!outside.join("new").exists());
    // A grant inside stays fine.
    std::fs::write(cwd.join("in"), "i\n").unwrap();
    let o = kapsel()
        .current_dir(&cwd)
        .env("KAPSEL_HOME", top.path().join("home"))
        .env("KAPSEL_TESTING", "1")
        .args(["--grants-from-plan", "-c", "cat in"])
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

// ---- escaped arguments ---------------------------------------------------------

/// Mutation: print `msg` raw in `usage_error`: the ESC reaches stderr.
#[test]
fn arguments_in_error_lines_are_escaped() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["--bad\x1b[31m"],
        vec!["explain", "KS-\x1b[31m"],
        vec!["missing\x1b[31m.sh"],
        vec!["--rw", "nodir\x1b[31m"],
        vec!["a.sh", "b\x1b[31m"],
    ] {
        let o = kapsel()
            .current_dir(dir.path())
            .env("KAPSEL_HOME", dir.path().join("home"))
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!err.contains('\x1b'), "{args:?}: raw ESC in {err:?}");
        assert!(err.contains("\\x1b[31m"), "{args:?}: {err:?}");
    }
}

// ---- input that is not UTF-8 -------------------------------------------------------

/// Mutation: go back to `std::env::args()`: the binary panics (exit 101).
#[test]
fn a_command_that_is_not_utf8_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let o = kapsel()
        .current_dir(dir.path())
        .env("KAPSEL_HOME", dir.path().join("home"))
        .arg("-c")
        .arg(std::ffi::OsStr::from_bytes(b"echo \xff"))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(64), "{err}");
    assert!(err.contains("argument 2 is not valid UTF-8"), "{err}");
}

/// Mutation: treat the read error as end of input again: exit 0, nothing
/// said, and the line after it never runs.
#[test]
fn a_prompt_line_that_is_not_utf8_is_refused_with_a_message() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let mut child = kapsel()
        .current_dir(dir.path())
        .env("KAPSEL_HOME", dir.path().join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"echo one\necho \xff\necho three\n")
        .unwrap();
    let o = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(64), "{err}");
    assert!(err.contains("not valid UTF-8"), "{err}");
    assert_eq!(String::from_utf8_lossy(&o.stdout), "one\n");
}
