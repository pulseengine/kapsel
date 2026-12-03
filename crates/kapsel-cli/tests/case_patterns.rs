//! `case` patterns through the binary, against what dash prints for the same
//! script: bracket expressions with quoted, escaped and expanded parts,
//! backslashes in unquoted values, long and many-star patterns, and a
//! `$(...)` in a pattern, which the check stage refuses.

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

/// R1: dash prints `quote escape bang var` for this script.
#[test]
fn bracket_members_that_are_quoted_escaped_or_expanded() {
    let t = tmp();
    let script = r#"case - in [a"-"c]) echo quote ;; *) echo no-quote ;; esac
case '*' in [\*]) echo escape ;; *) echo no-escape ;; esac
case x in [\!x]) echo bang ;; *) echo no-bang ;; esac
r=a-c
case b in [$r]) echo var ;; *) echo no-var ;; esac
case b in [a"-"c]) echo wrong ;; *) echo not-a-range ;; esac"#;
    let o = run(t.path(), script);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(o.stdout, "quote\nescape\nbang\nvar\nnot-a-range\n");
}

/// R2: a backslash in an unquoted parameter value escapes the next
/// character; quoted, the value matches itself. dash prints `star literal`.
#[test]
fn backslash_in_an_unquoted_value_escapes() {
    let t = tmp();
    let script = r#"p='\*'
case '*' in $p) echo star ;; *) echo no-star ;; esac
case ab in $p) echo wrong ;; *) echo literal ;; esac"#;
    let o = run(t.path(), script);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(o.stdout, "star\nliteral\n");
}

/// B1/B2 through the host: a 10,000-character subject matched against
/// itself as a quoted pattern, and a ten-star pattern on 40 `a`s.
#[test]
fn long_and_many_star_patterns_finish() {
    let t = tmp();
    std::fs::write(t.path().join("f10k"), "a".repeat(10_000)).unwrap();
    let forty = "a".repeat(40);
    let script = format!(
        "v=$(cat f10k)\ncase \"$v\" in \"$v\") echo long ;; esac\n\
         case {forty} in *a*a*a*a*a*a*a*a*a*a*b) echo wrong ;; *) echo stars ;; esac"
    );
    let start = std::time::Instant::now();
    let o = run(t.path(), &script);
    let took = start.elapsed();
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(o.stdout, "long\nstars\n");
    assert!(took < std::time::Duration::from_secs(20), "{took:?}");
}

/// B3: a `$(...)` in a pattern is refused by the check stage (exit 65 with
/// KS-R000), not declined by the compiler at run time (exit 70); the same
/// `case` with a plain pattern runs.
#[test]
fn command_substitution_in_a_pattern_is_refused_before_running() {
    let t = tmp();
    for planted in [
        "case x in $(echo x)) echo y ;; esac",
        "case x in a|\"$(echo x)\") echo y ;; esac",
    ] {
        let o = run(t.path(), planted);
        assert_eq!(o.code, Some(65), "{planted}: {}", o.stderr);
        assert!(o.stderr.contains("KS-R000"), "{planted}: {}", o.stderr);
        assert!(
            o.stderr.contains("`case` pattern"),
            "{planted}: {}",
            o.stderr
        );
        assert!(o.stdout.is_empty(), "{planted}: ran: {}", o.stdout);
    }
    let control = run(t.path(), "v=$(echo x)\ncase x in \"$v\") echo y ;; esac");
    assert_eq!(control.code, Some(0), "{}", control.stderr);
    assert_eq!(control.stdout, "y\n");
}
