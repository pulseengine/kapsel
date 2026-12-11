//! REQ-KS-070: `grep -r --exclude-dir=GLOB --include=GLOB`, and REQ-KS-071:
//! `lines -n`, through the shipped binary (`kapsel -c`), with the plan's
//! grants of the same commands.

use std::path::Path;

use assert_cmd::Command;

/// A scratch tree like a Rust and JS workspace: sources, a build directory at
/// the top and nested, and dependencies.
fn tree() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    for (f, text) in [
        ("src/a.rs", "alpha src\n"),
        ("src/a.txt", "alpha txt\n"),
        ("src/target/n.rs", "alpha nested\n"),
        ("target/debug/o.rs", "alpha out\n"),
        ("node_modules/x/i.js", "alpha dep\n"),
        ("top.rs", "alpha top\n"),
        ("f.txt", "one\ntwo\nthree\nfour\n"),
    ] {
        let f = p.join(f);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    }
    d
}

fn kapsel(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let mut cmd = Command::cargo_bin("kapsel").unwrap();
    cmd.current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("KAPSEL_HOME", dir.join(".home"))
        .args(args);
    // The test-only --grants-from-plan needs KAPSEL_TESTING=1.
    if args.first() == Some(&"--grants-from-plan") {
        cmd.env("KAPSEL_TESTING", "1");
    }
    let o = cmd.output().unwrap();
    (
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn run(dir: &Path, cmd: &str) -> (Option<i32>, String, String) {
    kapsel(dir, &["-c", cmd])
}

/// The plan's read grants of `cmd`, and whether they are dynamic.
fn reads(dir: &Path, cmd: &str) -> (Vec<String>, bool) {
    let (code, out, err) = kapsel(dir, &["check", "--json", "-c", cmd]);
    assert_eq!(code, Some(0), "{cmd}: {err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let g = &v["grants"];
    let read = g["read"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect();
    (read, g["dynamic"].as_bool().unwrap())
}

#[test]
fn exclude_dir_leaves_out_build_and_dependency_directories() {
    let d = tree();
    // Negative control: without the flag the walk reaches target/ and
    // node_modules/, which is what floods an agent's context.
    let (code, out, err) = run(d.path(), "grep -rn alpha .");
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("./target/debug/o.rs:1:alpha out"), "{out}");
    assert!(out.contains("./src/target/n.rs:1:alpha nested"), "{out}");
    assert!(out.contains("./node_modules/x/i.js:1:alpha dep"), "{out}");

    // The issue's repro (kapsel#199): a base-name match at any depth.
    let (code, out, err) = run(d.path(), "grep -rn --exclude-dir=target alpha .");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(
        out,
        "./node_modules/x/i.js:1:alpha dep\n./src/a.rs:1:alpha src\n\
         ./src/a.txt:1:alpha txt\n./top.rs:1:alpha top\n"
    );
    assert!(!out.contains("target"), "{out}");

    // Repeatable, separated form, a glob, a trailing slash; a bare `grep -r`.
    for cmd in [
        "grep -rn --exclude-dir target --exclude-dir=node_modules alpha",
        "grep -rn --exclude-dir='targ*' --exclude-dir node_modules/ alpha",
    ] {
        let (code, out, err) = run(d.path(), cmd);
        assert_eq!(code, Some(0), "{cmd}: {err}");
        assert_eq!(
            out, "src/a.rs:1:alpha src\nsrc/a.txt:1:alpha txt\ntop.rs:1:alpha top\n",
            "{cmd}"
        );
    }
}

#[test]
fn include_searches_only_matching_base_names() {
    let d = tree();
    let (code, out, err) = run(d.path(), "grep -r --include='*.rs' alpha src");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "src/a.rs:alpha src\nsrc/target/n.rs:alpha nested\n");
    // Both filters, separated forms.
    let (code, out, err) = run(
        d.path(),
        "grep -rl --include '*.rs' --include '*.js' --exclude-dir target alpha .",
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "./node_modules/x/i.js\n./src/a.rs\n./top.rs\n");
    // Nothing included: no match, status 1.
    let (code, out, _) = run(d.path(), "grep -r --include='*.py' alpha .");
    assert_eq!((code, out.as_str()), (Some(1), ""));
}

#[test]
fn command_line_operands_match_by_name_suffix_and_bare_dot_is_kept() {
    let d = tree();
    // A directory operand whose name (or a `/`-suffix of it) matches is
    // skipped, as GNU does.
    for cmd in [
        "grep -r --exclude-dir=src alpha src",
        "grep -r --exclude-dir=src alpha ./src",
    ] {
        let (code, out, err) = run(d.path(), cmd);
        assert_eq!((code, out.as_str()), (Some(1), ""), "{cmd}: {err}");
    }
    // The current directory of a bare `grep -r` is never excluded; `*` still
    // leaves out every subdirectory.
    let (code, out, err) = run(d.path(), "grep -r --exclude-dir='*' alpha");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "top.rs:alpha top\n");
    // --include applies to a file operand too; a missing one is still an
    // error.
    let (code, out, _) = run(d.path(), "grep --include='*.rs' alpha src/a.txt");
    assert_eq!((code, out.as_str()), (Some(1), ""));
    let (code, out, _) = run(d.path(), "grep --include='*.txt' alpha src/a.txt");
    assert_eq!((code, out.as_str()), (Some(0), "alpha txt\n"));
    let (code, _, err) = run(d.path(), "grep --include='*.rs' alpha missing.rs");
    assert_eq!(code, Some(2));
    assert!(
        err.contains("missing.rs: No such file or directory"),
        "{err}"
    );
}

#[test]
fn the_glob_values_are_never_grants() {
    let d = tree();
    // The plan's grants with the filters equal those without: excluding a
    // directory never widens them, and the glob is not a path.
    for (with, without) in [
        ("grep -rn --exclude-dir=target alpha .", "grep -rn alpha ."),
        (
            "grep -rn --exclude-dir target --include '*.rs' alpha src",
            "grep -rn alpha src",
        ),
        ("grep -r --include x alpha", "grep -r alpha"),
    ] {
        let a = reads(d.path(), with);
        assert_eq!(a, reads(d.path(), without), "{with}");
        assert!(!a.1, "{with}: dynamic");
        assert!(
            !a.0.iter()
                .any(|p| p.contains("target") || p.contains('*') || p == "x"),
            "{with}: {:?}",
            a.0
        );
    }
    // And the command runs under exactly the plan's grants.
    let (code, out, err) = kapsel(
        d.path(),
        &[
            "--grants-from-plan",
            "-c",
            "grep -rn --exclude-dir target alpha src",
        ],
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "src/a.rs:1:alpha src\nsrc/a.txt:1:alpha txt\n");
}

#[test]
fn unknown_grep_flags_still_exit_2_and_name_the_new_ones() {
    let d = tree();
    for cmd in [
        "grep -Z alpha f.txt",
        "grep -r --exclude=x alpha .",
        "grep -r --include-dir=x alpha .",
        // The long-only options have no short spelling.
        "grep -\u{1} x alpha f.txt",
    ] {
        let (code, out, err) = run(d.path(), cmd);
        assert_eq!(code, Some(2), "{cmd}: {err}");
        assert_eq!(out, "", "{cmd}");
        assert!(err.contains("unknown flag"), "{cmd}: {err}");
        assert!(
            err.contains(
                "kapsel's grep supports: -E -F -G -n -i -v -r -R -l -c -o -q -h -H -s -w \
                 -x -e PATTERN --include=GLOB --exclude-dir=GLOB"
            ),
            "{cmd}: {err}"
        );
    }
    let (code, _, err) = run(d.path(), "grep -r alpha --exclude-dir");
    assert_eq!(code, Some(2));
    assert!(
        err.contains("option '--exclude-dir' requires an argument"),
        "{err}"
    );
}

#[test]
fn lines_n_prefixes_grep_n_style_numbers() {
    let d = tree();
    // Negative control: without -n the lines are bare.
    let (code, out, err) = run(d.path(), "lines 2:3 f.txt");
    assert_eq!((code, out.as_str()), (Some(0), "two\nthree\n"), "{err}");
    for (cmd, want) in [
        ("lines -n 2:3 f.txt", "2:two\n3:three\n"),
        ("lines 2:3 -n f.txt", "2:two\n3:three\n"),
        ("lines -n 3: f.txt", "3:three\n4:four\n"),
        ("lines -n '$' f.txt", "4:four\n"),
        ("lines -n /two/,/three/ f.txt", "2:two\n3:three\n"),
        ("cat f.txt | lines -n 1:1", "1:one\n"),
        // The same numbers `grep -n` gives.
        ("grep -n t f.txt", "2:two\n3:three\n"),
    ] {
        let (code, out, err) = run(d.path(), cmd);
        assert_eq!((code, out.as_str()), (Some(0), want), "{cmd}: {err}");
    }
    // Still exact flags: anything else is a usage error naming `-n`.
    let (code, out, err) = run(d.path(), "lines -x 1:2 f.txt");
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(
        err.contains("unknown flag -x; kapsel's lines supports: -n"),
        "{err}"
    );
}
