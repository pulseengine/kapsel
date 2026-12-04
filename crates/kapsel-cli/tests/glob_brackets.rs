//! Pathname expansion of bracket expressions with quoted, escaped and
//! expanded members (#161), through the binary, against what dash prints for
//! the same script in a directory holding `-`, `b`, `*` and `x`. The same
//! script is corpus 053-glob-brackets.sh, compared with dash itself.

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

const SETUP: &str = "mkdir g && cd g\necho > ./-\necho > b\necho > '*'\necho > x\n";

/// (script line, what dash prints, planted). Planted: each lowered as literal text
/// before #161 was fixed. Controls: a plain bracket glob and texts that are
/// no pattern, which expanded the same before.
const CASES: &[(&str, &str, bool)] = &[
    ("echo [a\"-\"c]", "-", true),
    ("echo [\\*]", "*", true),
    ("r=a-c; echo [$r]", "b", true),
    ("echo [\\!x]", "x", true),
    ("p='*'; echo $p", "* - b x", true),
    ("for f in [a\"-\"c]; do echo \"$f\"; done", "-", true),
    ("echo [a-c]", "b", false),
    ("echo \\[b]", "[b]", false),
    ("echo \"[b]\"", "[b]", false),
    ("echo [a\"-\"c]z", "[a-c]z", false),
    ("p='*'; echo \"$p\"", "*", false),
];

#[test]
fn bracket_members_that_are_quoted_escaped_or_expanded_glob_as_in_dash() {
    let mut wrong = Vec::new();
    for (line, want, planted) in CASES {
        let t = tempfile::tempdir().unwrap();
        let o = run(t.path(), &format!("{SETUP}{line}\n"));
        let got = o.stdout.trim_end_matches('\n');
        if o.code != Some(0) || got != *want {
            wrong.push(format!(
                "{line:?} (planted: {planted}): want {want:?}, got {got:?} exit {:?}; {}",
                o.code, o.stderr
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
