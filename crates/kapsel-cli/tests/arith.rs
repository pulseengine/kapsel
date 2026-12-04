//! `$(( ))` through the binary: the errors that stop the script with status
//! 2, the cases where kapsel deliberately differs from dash (owner decision
//! 2026-12-04: a shift count outside 0..=63 and INT64_MIN / -1 or % -1 stop
//! with status 2 where dash prints a number; `$x` holding an expression
//! stops where dash substitutes the text first), and the order refusals.

use std::path::Path;
use std::process::{Command, Stdio};

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(dir: &Path, script: &str) -> Out {
    let o = Command::new(assert_cmd::cargo::cargo_bin("kapsel"))
        .current_dir(dir)
        .env("KAPSEL_HOME", dir.join(".kapsel"))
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

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// Each case prints `before`, fails in `$(( ))`, and must stop with status 2
/// before `never`, with the message on stderr.
#[test]
fn arithmetic_errors_stop_with_status_2() {
    let t = tmp();
    for (expr, msg) in [
        ("5 / d", "division by zero"),
        ("5 % d", "division by zero"),
        ("1 << 64", "shift count must be between 0 and 63"),
        ("1 >> 64", "shift count must be between 0 and 63"),
        ("1 << -1", "shift count must be between 0 and 63"),
        ("8 >> (0 - 1)", "shift count must be between 0 and 63"),
        ("min / -1", "division overflows"),
        ("min % -1", "division overflows"),
        ("min /= -1", "division overflows"),
        ("bad + 1", "`bad` is not a number: `abc`"),
        ("x += 1", "`x` is not a number: `1+2`"),
        ("$x * 3", "`x` is not a number: `1+2`"),
    ] {
        let script = format!(
            "d=0 bad=abc x=1+2 min=-9223372036854775808\necho before\necho \"$(({expr}))\"\necho never"
        );
        let o = run(t.path(), &script);
        assert_eq!(o.code, Some(2), "{expr}: {}", o.stderr);
        assert_eq!(o.stdout, "before\n", "{expr}");
        assert!(o.stderr.contains(msg), "{expr}: {}", o.stderr);
    }
}

/// In a `$(...)` the error ends the subshell only, as `exit 2` would.
#[test]
fn an_error_in_a_capture_ends_only_the_capture() {
    let t = tmp();
    let o = run(
        t.path(),
        "d=0; out=$(echo \"$((1 / d))\"); echo \"st $? [$out]\"",
    );
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "st 2 []\n"),
        "{}",
        o.stderr
    );
}

/// The edges that do not stop: 63 is the largest shift, INT64_MIN / 1 and
/// -1 / -1 are fine, and + - * wrap as dash's do.
#[test]
fn the_edges_next_to_the_errors_compute() {
    let t = tmp();
    let o = run(
        t.path(),
        "min=-9223372036854775808\n\
         echo $((1 << 63)) $((min >> 63)) $((min / 1)) $((-1 / -1)) $((min % 1))\n\
         echo $((9223372036854775807 + 1)) $((min - 1)) $((min * -1))",
    );
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (
            Some(0),
            "-9223372036854775808 -1 -9223372036854775808 1 0\n\
             -9223372036854775808 9223372036854775807 -9223372036854775808\n"
        ),
        "{}",
        o.stderr
    );
}

/// `&&`, `||` and `?:` evaluate only the operand that decides, so the
/// guarded division and the untaken assignments never run.
#[test]
fn short_circuit_skips_errors_and_assignments() {
    let t = tmp();
    let o = run(
        t.path(),
        "d=0\necho $((d && 1 / d)) $((1 || 1 / d)) $((d ? 1 / d : 7))\necho $((0 && (w = 1)))\necho \"[$w]\"",
    );
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "0 1 7\n0\n[]\n"),
        "{}",
        o.stderr
    );
}

/// An assignment inside `$(( ))` runs before the command's plain `$x`, so a
/// command that also uses the name outside `$(( ))` is refused; uses that
/// are all inside `$(( ))` keep their order and run.
#[test]
fn an_arithmetic_assignment_with_another_use_of_its_name_is_refused() {
    let t = tmp();
    for planted in [
        "echo $((x = 1)) $x",
        "x=2 y=$((x += 1))",
        "echo \"$((x += 1))\" \"${x:-0}\"",
        "for i in $((n = 1)) $n; do echo $i; done",
        "case $x in $((x = 1))) echo m ;; esac",
    ] {
        let o = run(t.path(), planted);
        assert_eq!(o.code, Some(65), "{planted}: {}", o.stderr);
        assert!(
            o.stderr.contains("while the same command also uses"),
            "{planted}: {}",
            o.stderr
        );
    }
    let o = run(
        t.path(),
        "x=2; echo $((x += 3)) $((x *= 2)) $((x - 1)); echo $x",
    );
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "5 10 9\n10\n"),
        "{}",
        o.stderr
    );
}

/// sh substitutes `$x`, `${x}` and `$1` as text before evaluating, so
/// `$x = 1` assigns to the variable whose name `$x` holds. kapsel refuses
/// an assignment to any `$` operand; the plain name stays assignable, and
/// reading through `$` is unchanged.
#[test]
fn an_assignment_to_a_dollar_operand_is_refused() {
    let t = tmp();
    for planted in [
        "x=y; echo $(($x = 5))",
        "x=y; echo $((${x} += 1))",
        "echo $(($1 = 5))",
        "x=1; echo $(($x <<= 1))",
    ] {
        let o = run(t.path(), planted);
        assert_ne!(o.code, Some(0), "{planted}: {}", o.stdout);
        assert!(
            o.stderr.contains("cannot be assigned to"),
            "{planted}: {}",
            o.stderr
        );
        assert!(o.stdout.is_empty(), "{planted} ran: {}", o.stdout);
    }
    let o = run(t.path(), "x=4; echo $(($x + 1)) $((x = $x * 2)); echo $x");
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "5 8\n8\n"),
        "{}",
        o.stderr
    );
    let o = run(t.path(), "x=1; echo $(($x == 1))");
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "1\n"),
        "{}",
        o.stderr
    );
}
