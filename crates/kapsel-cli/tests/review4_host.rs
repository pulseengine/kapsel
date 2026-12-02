//! The fourth independent review, host side, through the binary: inputs a
//! built-in accepts never panic or abort the host, and bad operands give the
//! built-in's normal error and status.

use std::process::{Command, Stdio};

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn kapsel(dir: &std::path::Path, pre: &[&str], script: &str) -> Out {
    let o = Command::new(assert_cmd::cargo::cargo_bin("kapsel"))
        .current_dir(dir)
        .env("KAPSEL_HOME", dir.join(".kapsel-home"))
        .args(pre)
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

fn run(script: &str) -> Out {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a"), "hi\n").unwrap();
    kapsel(d.path(), &[], script)
}

/// A plain failure of the built-in: status 1, its message, no panic text.
fn fails(script: &str, msg: &str) {
    let o = run(script);
    assert_eq!(o.code, Some(1), "{script}: {}", o.stderr);
    assert!(o.stderr.contains(msg), "{script}: {}", o.stderr);
    assert!(!o.stderr.contains("panicked"), "{script}: {}", o.stderr);
    assert_eq!(o.stdout, "", "{script}");
}

#[test]
fn printf_width_and_precision_are_bounded() {
    for s in [
        r#"printf "%.99999999999f" 1"#,
        r#"printf "%.99999999999e" 1"#,
        r#"printf "%.99999999999g" 1"#,
        r#"printf "%.*f" 99999999 1"#,
    ] {
        fails(s, "precision too large");
    }
    for s in [
        r#"printf "%18446744073709551615d" 1"#,
        r#"printf "%*d" 18446744073709551615 1"#,
        r#"printf "%-99999999999999s" x"#,
        r#"printf "%0999999999999d" 1"#,
        r#"printf "%99999999999c" x"#,
        r#"printf "%99999999999b" x"#,
        r#"printf "%999999999999d" 1"#,
        r#"printf "%*d" -99999999 1"#,
    ] {
        fails(s, "field width too large");
    }
    // The limit itself still works.
    let o = run(r#"printf "%4096d" 1"#);
    assert_eq!((o.code, o.stdout.len()), (Some(0), 4096));
    let o = run(r#"printf "%.4096f" 1"#);
    assert_eq!(o.code, Some(0));
}

#[test]
fn sed_line_number_overflow_is_an_error() {
    fails(r#"sed -n "99999999999999999999p" a"#, "too large");
    fails(r#"sed "s/h/x/99999999999999999999" a"#, "too large");
    let o = run(r#"sed -n "1p" a"#);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "hi\n"));
}

#[test]
fn sleep_out_of_range_is_an_error() {
    fails("sleep 1e300", "invalid time interval");
    fails("sleep 99999999999999999999d", "invalid time interval");
    let o = run("sleep -- 0");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let o = run("sleep -1");
    assert_eq!(o.code, Some(2));
}

#[test]
fn check_agrees_with_the_host_on_sleep() {
    let d = tempfile::tempdir().unwrap();
    let chk = |s: &str| kapsel(d.path(), &["check"], s).code;
    // sleep 1e300 fails in the host, so `|| sleep 1e300` can exit 1.
    assert_eq!(chk("cat missing.txt || sleep 1e300"), Some(0));
    // `sleep -- 0` always succeeds: the list is always 0 (KS-R001).
    assert_eq!(chk("cat missing.txt || sleep -- 0"), Some(65));
    assert_eq!(chk("cat missing.txt || sleep 0"), Some(65));
    // `sleep -1` always fails (usage error 2), so `! sleep -1` is always 0.
    assert_eq!(chk("cat missing.txt || sleep -1"), Some(0));
    assert_eq!(chk("cat missing.txt || ! sleep -1"), Some(65));
}

#[test]
fn seq_integers_are_exact_and_work_is_bounded() {
    let o = run("seq 9007199254740993 9007199254740994");
    assert_eq!(o.stdout, "9007199254740993\n9007199254740994\n");
    let o = run("seq -w 1e300 1e300");
    assert_eq!(o.code, Some(0));
    assert_eq!(o.stdout.trim_end().len(), 301);
    fails("seq 1 1e300", "range too large");
    fails(
        "seq 1 170141183460469231731687303715884105727",
        "range too large",
    );
    let o = run("seq 3 -1 1");
    assert_eq!(o.stdout, "3\n2\n1\n");
    let o = run("seq 1 0.5 2");
    assert_eq!(o.stdout, "1.0\n1.5\n2.0\n");
}

#[test]
fn grep_recursive_does_not_probe_through_a_link_outside_the_grants() {
    let d = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("f"), "secret\n").unwrap();
    std::fs::create_dir(outside.path().join("sub")).unwrap();
    std::fs::write(outside.path().join("sub/g"), "secret\n").unwrap();
    std::fs::create_dir(d.path().join("t")).unwrap();
    std::fs::write(d.path().join("t/in"), "secret\n").unwrap();
    std::os::unix::fs::symlink(outside.path().join("f"), d.path().join("t/lf")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("sub"), d.path().join("t/ld")).unwrap();
    let o = kapsel(d.path(), &[], "grep -R secret t");
    // Only the file inside the grants; the links are skipped silently.
    assert_eq!(o.stdout, "t/in:secret\n", "{}", o.stderr);
    assert_eq!(o.stderr, "");
    assert_eq!(o.code, Some(0));
}

#[test]
fn positional_parameters_are_empty() {
    let o = run(r#"test "$#" -eq 0; echo $?"#);
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "0\n"),
        "{}",
        o.stderr
    );
    let o = run(r#"for i in "$@"; do echo "arg[$i]"; done"#);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), ""));
    let o = run(r#"echo "[$#][$*][$@]" "x$@y"; echo $#"#);
    assert_eq!(o.stdout, "[0][][] xy\n0\n");
    let o = run(r#"set_n=$#; echo "$set_n"; for i in $@ $*; do echo "arg[$i]"; done"#);
    assert_eq!(o.stdout, "0\n");
    // `"$@"` makes no field, `"$*"` makes one empty field.
    let o = run(r#"printf '[%s]' "$@" "$*"; echo"#);
    assert_eq!(o.stdout, "[]\n");
}

#[test]
fn hash_is_never_empty_for_ks_r017() {
    let d = tempfile::tempdir().unwrap();
    // `$#` is exempt from the unset-variable rule: it is never empty.
    let o = kapsel(d.path(), &["check"], r#"cat "$#/x""#);
    assert!(!o.stderr.contains("KS-R017"), "{}", o.stderr);
    let o = kapsel(d.path(), &["check"], r#"cat "$D/x""#);
    assert!(o.stderr.contains("KS-R017"), "{}", o.stderr);
    // And it holds at run time, quoted or not, even as the only word.
    let o = kapsel(
        d.path(),
        &[],
        r#"x=$#; test -n "$x" && echo "[$#]"; echo "$#""#,
    );
    assert_eq!(o.stdout, "[0]\n0\n");
}
