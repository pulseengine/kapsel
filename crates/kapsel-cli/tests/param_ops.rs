//! Parameter operators through the binary: the forms kapsel refuses because
//! its expansion order or reading would differ from sh, and the bound on
//! trim work. Each planted script has a control that runs as dash runs it.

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

fn refused(dir: &Path, script: &str, needle: &str) {
    let o = run(dir, script);
    assert_eq!(o.code, Some(65), "{script}: {}", o.stderr);
    assert!(o.stderr.contains("KS-R000"), "{script}: {}", o.stderr);
    assert!(o.stderr.contains(needle), "{script}: {}", o.stderr);
}

/// `${x:=w}` / `${x=w}` run before the command's other expansions in
/// kapsel, so a command that also reads or assigns x is refused (dash would
/// print `hello`, kapsel `hello hello`; dash sets z=5, kapsel z=). The
/// controls assign first, as the help says, and print what dash prints.
#[test]
fn an_assigning_operator_with_another_use_of_its_name_is_refused() {
    let t = tmp();
    for planted in [
        "echo $x ${x:=hello}",
        "x= y=${x:=5} z=$x",
        "case $x in ${x:=a}) echo m ;; esac",
        "for i in ${x:=a} \"$x\"; do echo $i; done",
        "echo \"${x=a}\" > \"$x\"",
        "cat <<E\n${x:=a} $x\nE",
        "echo ${x:=a} ${x:-b}",
    ] {
        refused(
            t.path(),
            planted,
            "assigns `x` while the same command also uses `x`",
        );
    }
    let o = run(t.path(), ": \"${x:=hello}\"; echo $x \"${x:-other}\"");
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "hello hello\n"),
        "{}",
        o.stderr
    );
    let o = run(t.path(), "x=; : \"${x:=5}\"; y=$x z=$x; echo $x $y $z");
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "5 5 5\n"),
        "{}",
        o.stderr
    );
}

/// dash: `${1:=a}` is "bad variable name", status 2. kapsel refuses it.
#[test]
fn an_assigning_operator_on_a_positional_parameter_is_refused() {
    let t = tmp();
    refused(t.path(), "echo ${1:=a}", "positional parameter `1`");
    refused(t.path(), "echo ${2=b}", "positional parameter `2`");
    let o = run(t.path(), "echo ${1:-a} ${2-b}");
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "a b\n"),
        "{}",
        o.stderr
    );
}

/// sh expands a leading `~` in the word; kapsel refuses it as it refuses a
/// bare `~`.
#[test]
fn a_tilde_at_the_start_of_an_operator_word_is_refused() {
    let t = tmp();
    refused(t.path(), "echo ${x:-~}", "$HOME");
    refused(t.path(), "echo \"${x:-~/bin}\"", "$HOME");
    let o = run(t.path(), "HOME=/h; echo \"${x:-$HOME/bin}\" ${x:-a~b}");
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "/h/bin a~b\n"),
        "{}",
        o.stderr
    );
}

/// A trim of a 100,000-character value that would take minutes of matching
/// stops at the work budget with status 2 and a message; one that finds its
/// cut early still succeeds.
#[test]
fn a_trim_of_a_long_value_is_bounded() {
    let t = tmp();
    std::fs::write(t.path().join("big"), "a".repeat(100_000)).unwrap();
    let start = std::time::Instant::now();
    let o = run(t.path(), "v=$(cat big); echo \"${v#*Z}\"; echo after");
    let took = start.elapsed();
    assert_eq!(o.code, Some(2), "{}", o.stderr);
    assert_eq!(o.stdout, "", "{}", o.stderr);
    assert!(
        o.stderr.contains("more matching work than kapsel allows"),
        "{}",
        o.stderr
    );
    assert!(took < std::time::Duration::from_secs(10), "{took:?}");
    let o = run(t.path(), "v=$(cat big)/tail; echo \"${v##*/}\"");
    assert_eq!(
        (o.code, o.stdout.as_str()),
        (Some(0), "tail\n"),
        "{}",
        o.stderr
    );
}
