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
    let o = run(t.path(), "x=4; echo $(($x + 1)) $((x = x * 2)); echo $x");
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

/// A compound assignment evaluates its value first and then reads the name,
/// as dash does: `x += (x = 5)` adds 5 to 5.
#[test]
fn a_compound_assignment_reads_its_name_after_its_value() {
    let t = tmp();
    for (script, want) in [
        ("x=1; echo $(( x += (x = 5) ))", "10\n"),
        ("x=1; echo $(( x *= (x = 5) + 1 ))", "30\n"),
        ("x=1; echo $(( x -= 1 )); echo $x", "0\n0\n"),
    ] {
        let o = run(t.path(), script);
        assert_eq!(
            (o.code, o.stdout.as_str()),
            (Some(0), want),
            "{script}: {}",
            o.stderr
        );
    }
}

/// sh substitutes `$x` before the expression runs, so an expression that
/// assigns `x` and reads `$x` is refused; either one alone runs.
#[test]
fn a_dollar_read_of_a_name_the_expression_assigns_is_refused() {
    let t = tmp();
    for planted in [
        "x=3; echo $(( (x=5) + $x ))",
        "x=3; echo $(( ${x} + (x += 1) ))",
    ] {
        let o = run(t.path(), planted);
        assert_eq!(o.code, Some(65), "{planted}: {}", o.stdout);
        assert!(
            o.stderr.contains("before the assignment runs"),
            "{planted}: {}",
            o.stderr
        );
    }
    for (script, want) in [
        ("x=3; echo $(( $x + 1 ))", "4\n"),
        ("echo $((x=5)) $(($x))", "5 5\n"),
        ("x=3; echo $(( (y=5) + $x ))", "8\n"),
    ] {
        let o = run(t.path(), script);
        assert_eq!(
            (o.code, o.stdout.as_str()),
            (Some(0), want),
            "{script}: {}",
            o.stderr
        );
    }
}

/// sh expands a command's assignments in order, each seeing the earlier
/// ones; kapsel computes `$(( ))`, operators and `$(...)` first, so a later
/// value that reads an earlier assignment through one of them is refused.
#[test]
fn a_later_assignment_reading_an_earlier_one_is_refused() {
    let t = tmp();
    for planted in [
        "X=1 Y=$((X+1)); echo $Y",
        "X=7; X=1 Y=${X:-9}; echo $Y",
        "X=7; X=1 Y=${Z:-$X}; echo $Y",
        "X=7; X=1 Y=$(echo $X); echo $Y",
        "X=7; X=1 Y=\"$(echo ${X})\"; echo $Y",
        "X=7; X=1 Y=$((X = 2)); echo $Y",
        "X=1 Y=$((X+1)) echo hi",
    ] {
        let o = run(t.path(), planted);
        assert_eq!(o.code, Some(65), "{planted}: {}", o.stdout);
        assert!(
            o.stderr
                .contains("which an earlier assignment in the same command sets")
                || o.stderr.contains("while the same command also uses"),
            "{planted}: {}",
            o.stderr
        );
    }
    for (script, want) in [
        ("X=7; X=1 Y=$X; echo $Y", "1\n"),
        ("X=1; Y=$((X+1)); echo $Y", "2\n"),
        ("X=7; Y=$((X+1)) X=1; echo $Y $X", "8 1\n"),
        ("X=1 Y=$(echo $XY); echo \"[$Y]\"", "[]\n"),
    ] {
        let o = run(t.path(), script);
        assert_eq!(
            (o.code, o.stdout.as_str()),
            (Some(0), want),
            "{script}: {}",
            o.stderr
        );
    }
}

/// sh expands a clause's patterns one at a time and stops at the first
/// match; kapsel expands them all, so a pattern part that can fail or
/// assign is refused.
#[test]
fn a_case_pattern_that_can_fail_or_assign_is_refused() {
    let t = tmp();
    for planted in [
        "d=0; case 1 in 1|$((1/d))) echo one;; esac",
        "case 1 in 1|$((n=5))) ;; esac",
        "case 1 in 1|${n:=5}) ;; esac",
        "case 1 in 1|${n=5}) ;; esac",
        "case 1 in 1|${n:?}) ;; esac",
        "case 1 in 1|\"${n?}\") ;; esac",
    ] {
        let o = run(t.path(), planted);
        assert_eq!(o.code, Some(65), "{planted}: {}", o.stdout);
        assert!(
            o.stderr.contains("in a `case` pattern runs even when"),
            "{planted}: {}",
            o.stderr
        );
    }
    let o = run(t.path(), "n=; case 1 in ${n:-1}|${n#x}) echo one;; esac");
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "one\n"),
        "{}",
        o.stderr
    );
}

/// A variable's value outside the signed 64-bit range stops with status 2,
/// as dash's "Illegal number"; the range's ends are accepted. White space
/// around the value (including `\r`, `\v`, `\f`) is ignored.
#[test]
fn variable_values_out_of_range_stop_and_white_space_is_ignored() {
    let t = tmp();
    for v in [
        "99999999999999999999",
        "0x8000000000000000",
        "-9223372036854775809",
        "9223372036854775808",
        "01777777777777777777777",
    ] {
        let o = run(
            t.path(),
            &format!("x={v}; echo before; echo $((x+0)); echo never"),
        );
        assert_eq!(
            (o.code, o.stdout.as_str()),
            (Some(2), "before\n"),
            "{v}: {}",
            o.stderr
        );
        assert!(
            o.stderr.contains("out of the signed 64-bit range"),
            "{v}: {}",
            o.stderr
        );
    }
    for (v, want) in [
        ("9223372036854775807", "9223372036854775807\n"),
        ("-9223372036854775808", "-9223372036854775808\n"),
        ("-0x8000000000000000", "-9223372036854775808\n"),
        ("0x7fffffffffffffff", "9223372036854775807\n"),
    ] {
        let o = run(t.path(), &format!("x={v}; echo $((x+0))"));
        assert_eq!(
            (o.code, o.stdout.as_str()),
            (Some(0), want),
            "{v}: {}",
            o.stderr
        );
    }
    let o = run(
        t.path(),
        "echo $((99999999999999999999)) $((0x8000000000000000))",
    );
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "9223372036854775807 9223372036854775807\n"),
        "{}",
        o.stderr
    );
    let o = run(t.path(), "x=$(printf '5\\r'); echo $((x+1))");
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "6\n"),
        "{}",
        o.stderr
    );
    let o = run(t.path(), "x=$(printf '\\v\\f 5 \\r\\f'); echo $((x+1))");
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "6\n"),
        "{}",
        o.stderr
    );
}
