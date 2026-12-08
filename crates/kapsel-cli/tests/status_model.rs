// rivet: verifies VER-KS-037
//! REQ-KS-029's differential test: every entry of KS-R001's status model
//! (`kapsel_check::model::MODEL`) against the host. Each entry's probes run
//! through the binary in environments that make built-ins succeed, fail,
//! fail to write (standard output a broken pipe) and fail to redirect
//! (`out.txt` a directory), with variables that are empty, operators, words
//! that split and numbers. The script's exit code is the probe's status; it
//! must be one the model allows for the probe's last simple command: one it
//! returns or exits with, the status before it (for "exits with the status
//! before it", measured by running the script without its last command), or
//! its capture's status (measured by running the capture alone).
//!
//! A status outside the set means the model claims less failure than the
//! host can produce, and a KS-R001 refusal built on it would be wrong.

use std::path::Path;
use std::process::{Command, Stdio};

use kapsel_check::model::{MODEL, Outcomes, Set, outcomes};
use kapsel_syntax::ast;

fn kapsel() -> std::path::PathBuf {
    assert_cmd::cargo::cargo_bin("kapsel")
}

struct Env {
    files: &'static [(&'static str, &'static str)],
    dirs: &'static [&'static str],
    vars: &'static [(&'static str, &'static str)],
    broken_pipe: bool,
    /// `V` is 6,000 characters: a trim of it (`${V%x}`) passes the host's
    /// `TRIM_BUDGET` and exits 2.
    long_v: bool,
}

const ENVS: &[Env] = &[
    Env {
        files: &[],
        dirs: &[],
        vars: &[],
        broken_pipe: false,
        long_v: false,
    },
    Env {
        files: &[("a", "a\nx\n"), ("f", "")],
        dirs: &["d", "out.txt"],
        vars: &[("V", "o"), ("N", "3"), ("U", "u")],
        broken_pipe: false,
        long_v: false,
    },
    Env {
        files: &[("a", "a\nx\n"), ("out.txt", "")],
        dirs: &["d"],
        vars: &[("V", "x y"), ("N", "300")],
        broken_pipe: true,
        long_v: false,
    },
    Env {
        files: &[],
        dirs: &["out.txt"],
        vars: &[("V", ""), ("N", "-1")],
        broken_pipe: true,
        long_v: false,
    },
    Env {
        files: &[("a", "")],
        dirs: &[],
        vars: &[("V", "("), ("N", "x")],
        broken_pipe: false,
        long_v: false,
    },
    Env {
        files: &[("a", "1\n")],
        dirs: &["d"],
        vars: &[("V", "-n"), ("N", "256")],
        broken_pipe: false,
        long_v: false,
    },
    Env {
        files: &[("a", "x\n")],
        dirs: &[],
        vars: &[("N", "1")],
        broken_pipe: true,
        long_v: true,
    },
];

fn run(script: &str, env: &Env, dir: &Path) -> Option<i32> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    for (f, text) in env.files {
        std::fs::write(dir.join(f), text).unwrap();
    }
    for d in env.dirs {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    let mut cmd = Command::new(kapsel());
    cmd.current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("KAPSEL_HOME", dir.join(".home"))
        .args(["-c", script])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    for (k, v) in env.vars {
        cmd.env(k, v);
    }
    if env.long_v {
        cmd.env("V", "a".repeat(6000));
    }
    if env.broken_pipe {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        cmd.stdout(writer);
    } else {
        cmd.stdout(Stdio::null());
    }
    let st = cmd.status().unwrap();
    st.code()
}

/// The last simple command of the script, and the script without it (when
/// the last item is `PREFIX; LAST`).
fn last_simple(script: &str) -> (ast::SimpleCommand, Option<String>) {
    let parsed = kapsel_syntax::parse(script).unwrap();
    let item = parsed.items.last().unwrap();
    let ast::Command::Simple(s) = item.first.commands.last().unwrap() else {
        panic!("{script}: the probe's last command is not simple");
    };
    let prefix = script.rsplit_once("; ").map(|(p, _)| p.to_string());
    (s.clone(), prefix)
}

/// Runs `probe` in every environment and returns each run whose status the
/// outcomes `o` do not allow.
fn violations(probe: &str, o: &Outcomes, dir: &Path) -> (usize, Vec<String>) {
    let (_, prefix) = last_simple(probe);
    let mut out = Vec::new();
    let mut runs = 0;
    for (i, env) in ENVS.iter().enumerate() {
        runs += 1;
        let Some(code) = run(probe, env, dir) else {
            out.push(format!("{probe:?} env {i}: killed by a signal"));
            continue;
        };
        let code8 = code as u8;
        let mut ok = o.returns.contains(code8) || o.exits.contains(code8);
        if o.exits_with_previous {
            let before = run(prefix.as_deref().unwrap_or("true"), env, dir);
            ok |= before == Some(code);
        }
        if o.returns_last_capture {
            let inner = probe
                .split_once("$(")
                .and_then(|(_, r)| r.rsplit_once(')'))
                .map(|(c, _)| c.to_string())
                .unwrap();
            ok |= run(&inner, env, dir) == Some(code);
        }
        if !ok {
            out.push(format!(
                "{probe:?} env {i}: status {code}, the model allows {o:?}"
            ));
        }
    }
    (runs, out)
}

#[test]
fn every_model_entry_holds_against_the_host() {
    let root = tempfile::tempdir().unwrap();
    let mut checked = 0;
    let mut failures = Vec::new();
    for e in MODEL {
        for (n, probe) in e.probes.iter().enumerate() {
            let (s, _) = last_simple(probe);
            let o = outcomes(&s);
            assert!(
                o.entries.contains(&e.id),
                "{probe:?} reads as {:?}",
                o.entries
            );
            let dir = root.path().join(format!("{}-{n}", e.id));
            let (runs, v) = violations(probe, &o, &dir);
            checked += runs;
            failures.extend(v.into_iter().map(|f| format!("{} {f}", e.id)));
        }
    }
    eprintln!("{checked} probe runs against the status model");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(checked > 400, "{checked}");
}

/// Negative control: the same runs catch an entry that claims too little.
/// Planted: `echo` as {0} (it is 1 on a broken pipe), `test` with an
/// expansion as {0} (`test -n "$V"` is 1 with V empty), a failing redirect
/// left out (`true > out.txt` is 1 when out.txt is a directory); and the
/// three model bugs of the PR #175 review: a trim that cannot fail (`${V%x}`
/// of a long value exits 2), `"$@"` read as one word (`test x "$@"` was
/// never true; the host gives 0), and the `/dev/null` sink (none planted:
/// M28 claims {0}, and the real runs below hold it on a broken pipe).
#[test]
fn the_differential_test_catches_a_model_that_claims_too_little() {
    let root = tempfile::tempdir().unwrap();
    let zero = Set::of(&[0]);
    let never_true = Set::of(&[1, 2]);
    for (probe, entry, planted) in [
        ("echo hi", "M18", zero),
        ("test -n \"$V\"", "M07", zero),
        ("true > out.txt", "M26", zero),
        ("true \"${V%x}\"", "M27", zero),
        ("X=${V#x}", "M27", zero),
        ("test x \"$@\"", "M07", never_true),
    ] {
        let (s, _) = last_simple(probe);
        let mut o = outcomes(&s);
        assert!(o.entries.contains(&entry), "{probe:?}: {:?}", o.entries);
        // The real entry holds.
        let (_, v) = violations(probe, &o, &root.path().join("real"));
        assert!(v.is_empty(), "{v:?}");
        // The planted one does not.
        o.returns = planted;
        o.exits = Set::EMPTY;
        let (_, v) = violations(probe, &o, &root.path().join("planted"));
        assert!(
            !v.is_empty(),
            "{probe:?}: a model of returns {planted} went unnoticed"
        );
    }
    // M28 / M29 hold where a write would fail: a broken pipe.
    for probe in ["echo -n", "echo hi > /dev/null", "printf '%s'", "printf ''"] {
        let (s, _) = last_simple(probe);
        let o = outcomes(&s);
        assert_eq!(o.returns, zero, "{probe:?}: {:?}", o.entries);
        assert_eq!(
            run(probe, &ENVS[2], &root.path().join("null")),
            Some(0),
            "{probe:?}"
        );
    }
}

/// Right-hand sides v0.3.0 refused as always 0 that the model shows can
/// fail: each gets a plan and, in the environment named, exits with the
/// status given. The control (`X=$((1 + 2))`) is still refused.
#[test]
fn v030_false_refusals_run_and_fail() {
    let root = tempfile::tempdir().unwrap();
    for (script, env, want) in [
        // A `$(( ))` that faults exits 2 (M27).
        ("cat missing.txt || X=$((1 / 0))", 0, 2),
        // `echo` fails on a broken pipe, and the bare `exit` passes it on.
        (
            "cat missing.txt || for i in a; do echo hi; exit; done",
            2,
            1,
        ),
        (
            "cat missing.txt || for i in a; do printf '%s\\n' x; exit; done",
            2,
            1,
        ),
    ] {
        let code = run(script, &ENVS[env], &root.path().join("f"));
        assert_eq!(code, Some(want), "{script:?}");
    }
    let code = run(
        "cat missing.txt || X=$((1 + 2))",
        &ENVS[0],
        &root.path().join("c"),
    );
    assert_eq!(code, Some(65), "the control is refused (KS-R001)");
}
