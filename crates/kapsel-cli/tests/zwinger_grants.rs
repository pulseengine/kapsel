// rivet: verifies VER-KS-036
//! REQ-KS-023 / DD-KS-007: under zwinger the grants come from
//! ZWINGER_GRANTS only, and a plan kapsel cannot read exits 78 before
//! anything runs. Without ZWINGER_PROFILE and ZWINGER_GRANTS, v0.3's
//! standalone grants (the current directory and the flags) are unchanged.

use std::path::PathBuf;

use assert_cmd::Command;

struct Tree {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Tree {
    /// `cwd/local.txt`, `granted/a.txt`, `secret/s.txt`, `out/`, and
    /// `repo/` with `.env`, `ok.txt`, `sec/pub.txt`, `sec/priv.txt` and
    /// `locked/f.txt`. The root is the physical path (macOS: /private/var).
    fn new() -> Tree {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for d in ["cwd", "granted", "secret", "out", "repo/sec", "repo/locked"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for (f, t) in [
            ("cwd/local.txt", "local\n"),
            ("granted/a.txt", "granted\n"),
            ("secret/s.txt", "secret\n"),
            ("repo/.env", "TOKEN=x\n"),
            ("repo/ok.txt", "ok\n"),
            ("repo/sec/pub.txt", "pub\n"),
            ("repo/sec/priv.txt", "priv\n"),
            ("repo/locked/f.txt", "locked\n"),
        ] {
            std::fs::write(root.join(f), t).unwrap();
        }
        Tree { _tmp: tmp, root }
    }

    fn p(&self, rel: &str) -> String {
        self.root.join(rel).display().to_string()
    }

    /// The plan for `read` and `write` (relative to the root) and the deny lists.
    fn plan(
        &self,
        read: &[&str],
        write: &[&str],
        deny_read: &[&str],
        deny_write: &[&str],
    ) -> String {
        let list = |v: &[&str]| {
            serde_json::Value::Array(
                v.iter()
                    .map(|r| serde_json::Value::String(self.p(r)))
                    .collect(),
            )
        };
        serde_json::json!({
            "schema": "zwinger.grants.v1",
            "read": list(read),
            "write": list(write),
            "deny_read": list(deny_read),
            "deny_write": list(deny_write),
            "noexec": list(write),
            "exec": [],
        })
        .to_string()
    }

    /// The standard plan: `granted` read, `out` written.
    fn std_plan(&self) -> String {
        self.plan(&["granted"], &["out"], &[], &[])
    }

    /// Runs kapsel in `cwd/` with only the given environment added.
    fn run(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        self.run_stdin(env, args, "")
    }

    fn run_stdin(&self, env: &[(&str, &str)], args: &[&str], stdin: &str) -> Out {
        let mut c = Command::cargo_bin("kapsel").unwrap();
        c.current_dir(self.root.join("cwd"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("KAPSEL_HOME", self.root.join("home"))
            .args(args)
            .write_stdin(stdin);
        for (k, v) in env {
            c.env(k, v);
        }
        let o = c.output().unwrap();
        Out {
            code: o.status.code(),
            out: String::from_utf8_lossy(&o.stdout).into_owned(),
            err: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }
}

#[derive(Debug)]
struct Out {
    code: Option<i32>,
    out: String,
    err: String,
}

fn cat(path: &str) -> String {
    format!("cat '{path}'")
}

/// The passing case and its control: a granted directory is read, an
/// ungranted one is not; a write entry is written, a read entry is not.
#[test]
fn reads_a_granted_directory_and_not_an_ungranted_one() {
    let t = Tree::new();
    let plan = t.std_plan();
    let env = [("ZWINGER_GRANTS", plan.as_str())];
    let r = t.run(&env, &["-c", &cat(&t.p("granted/a.txt"))]);
    assert_eq!(
        (r.code, r.out.as_str()),
        (Some(0), "granted\n"),
        "{}",
        r.err
    );
    // Control: the same command on a directory the plan does not name.
    let r = t.run(&env, &["-c", &cat(&t.p("secret/s.txt"))]);
    assert_eq!(r.code, Some(1), "{r:?}");
    assert_eq!(r.out, "");
    assert!(r.err.contains("outside the session's grants"), "{}", r.err);
    // A write entry is read-write, a read entry read-only.
    let w = t.p("out/w.txt");
    let r = t.run(&env, &["-c", &format!("echo hi > '{w}' && cat '{w}'")]);
    assert_eq!((r.code, r.out.as_str()), (Some(0), "hi\n"), "{}", r.err);
    let r = t.run(
        &env,
        &["-c", &format!("echo hi > '{}'", t.p("granted/w.txt"))],
    );
    assert_eq!(r.code, Some(1), "{r:?}");
    assert!(!t.root.join("granted/w.txt").exists());
    // The ZWINGER_PROFILE name alone does not change the grants.
    let env = [
        ("ZWINGER_GRANTS", plan.as_str()),
        ("ZWINGER_PROFILE", "demo"),
    ];
    let r = t.run(&env, &["-c", &cat(&t.p("granted/a.txt"))]);
    assert_eq!(
        (r.code, r.out.as_str()),
        (Some(0), "granted\n"),
        "{}",
        r.err
    );
}

/// Planted: under zwinger the current directory is not granted unless the
/// plan names it. Control: standalone, it is.
#[test]
fn the_current_directory_is_not_granted_under_zwinger() {
    let t = Tree::new();
    let plan = t.std_plan();
    let r = t.run(&[("ZWINGER_GRANTS", &plan)], &["-c", "cat local.txt"]);
    assert_eq!(r.code, Some(1), "{r:?}");
    assert!(r.err.contains("outside the session's grants"), "{}", r.err);
    let r = t.run(&[("ZWINGER_GRANTS", &plan)], &["-c", "echo x > new.txt"]);
    assert_eq!(r.code, Some(1), "{r:?}");
    assert!(!t.root.join("cwd/new.txt").exists());
    // Named in the plan, it is granted.
    let plan = t.plan(&["cwd"], &[], &[], &[]);
    let r = t.run(&[("ZWINGER_GRANTS", &plan)], &["-c", "cat local.txt"]);
    assert_eq!((r.code, r.out.as_str()), (Some(0), "local\n"), "{}", r.err);
    // Standalone (control).
    let r = t.run(&[], &["-c", "cat local.txt"]);
    assert_eq!((r.code, r.out.as_str()), (Some(0), "local\n"), "{}", r.err);
}

/// Standalone behaviour is v0.3's: the current directory and the flags.
#[test]
fn standalone_grants_are_unchanged() {
    let t = Tree::new();
    let r = t.run(&[], &["-c", &cat(&t.p("granted/a.txt"))]);
    assert_eq!(r.code, Some(1), "{r:?}");
    let r = t.run(
        &[],
        &["--ro", &t.p("granted"), "-c", &cat(&t.p("granted/a.txt"))],
    );
    assert_eq!(
        (r.code, r.out.as_str()),
        (Some(0), "granted\n"),
        "{}",
        r.err
    );
    let r = t.run(&[], &["--rw", &t.p("out"), "-c", "echo x > ../out/x.txt"]);
    assert_eq!(r.code, Some(0), "{r:?}");
    assert!(t.root.join("out/x.txt").exists());
}

/// Planted: the grant flags are refused under zwinger (exit 64), with
/// either variable set. Control: the same flags standalone run.
#[test]
fn grant_flags_are_refused_under_zwinger() {
    let t = Tree::new();
    let plan = t.std_plan();
    let flagsets: [&[&str]; 3] = [
        &["--rw", "/tmp"],
        &["--ro", "/tmp"],
        &["--ro", "/tmp", "--rw", "/tmp"],
    ];
    for env in [
        vec![("ZWINGER_GRANTS", plan.as_str())],
        vec![
            ("ZWINGER_PROFILE", "demo"),
            ("ZWINGER_GRANTS", plan.as_str()),
        ],
        vec![("ZWINGER_PROFILE", "demo")],
    ] {
        for flags in flagsets {
            for tail in [&["-c", "echo ran"][..], &["check", "-c", "echo ran"][..]] {
                let mut args = flags.to_vec();
                args.extend_from_slice(tail);
                let r = t.run(&env, &args);
                assert_eq!(r.code, Some(64), "{env:?} {args:?}: {r:?}");
                assert_eq!(r.out, "", "{args:?}");
                assert!(
                    r.err.contains("refused: kapsel runs under zwinger"),
                    "{}",
                    r.err
                );
            }
        }
    }
    // The test-only flags too, even with KAPSEL_TESTING=1.
    let r = t.run(
        &[("ZWINGER_GRANTS", &plan), ("KAPSEL_TESTING", "1")],
        &["--grants-from-plan", "-c", "echo ran"],
    );
    assert_eq!(r.code, Some(64), "{r:?}");
    assert!(r.err.contains("--grants-from-plan refused"), "{}", r.err);
    // Control.
    let r = t.run(&[], &["--ro", &t.p("granted"), "-c", "echo ran"]);
    assert_eq!((r.code, r.out.as_str()), (Some(0), "ran\n"), "{}", r.err);
}

/// Planted: every plan kapsel cannot read exits 78 and runs nothing, in
/// every mode but `explain`. Control: the valid plan runs.
#[test]
fn a_plan_kapsel_cannot_read_exits_78() {
    let t = Tree::new();
    let ok = r#""read":[],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":[]"#;
    let s = |body: &str| format!(r#"{{"schema":"zwinger.grants.v1",{body}}}"#);
    let cases: Vec<(Option<String>, &str)> = vec![
        (None, "not set, but ZWINGER_PROFILE is"),
        (Some(String::new()), "empty"),
        (Some("{\"schema\":".into()), "not valid JSON"),
        (Some("[1]".into()), "not a JSON object"),
        (Some(format!("{{{ok}}}")), "missing key `schema`"),
        (
            Some(format!(r#"{{"schema":"zwinger.grants.v2",{ok}}}"#)),
            "unknown schema `zwinger.grants.v2`",
        ),
        (
            Some(s(
                r#""read":[],"write":[],"deny_read":[],"deny_write":[],"noexec":[]"#,
            )),
            "missing field `exec`",
        ),
        (
            Some(s(&format!(r#"{ok},"list":["/"]"#))),
            "unknown field `list`",
        ),
        (
            Some(s(&format!(r#""write":["/"],{ok}"#))),
            "duplicate field `write`",
        ),
        (
            Some(s(
                r#""read":["granted"],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":[]"#,
            )),
            "not an absolute path",
        ),
        (
            Some(s(
                r#""read":["/x/../etc"],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":[]"#,
            )),
            "not an absolute path",
        ),
        (
            Some(s(
                r#""read":[],"write":[],"deny_read":[7],"deny_write":[],"noexec":[],"exec":[]"#,
            )),
            "invalid type",
        ),
        (
            Some(s(
                r#""read":[],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":["/bin/sh"]"#,
            )),
            "before v0.5",
        ),
    ];
    let marker = t.root.join("out/ran");
    let script = format!("echo ran > '{}'", marker.display());
    for (grants, want) in &cases {
        let mut env = vec![("ZWINGER_PROFILE", "demo")];
        if let Some(g) = grants {
            env.push(("ZWINGER_GRANTS", g.as_str()));
        }
        for args in [
            vec!["-c", script.as_str()],
            vec!["check", "-c", script.as_str()],
            vec!["compile", "-c", script.as_str(), "-o", "x.wasm"],
        ] {
            let r = t.run(&env, &args);
            assert_eq!(r.code, Some(78), "{grants:?} {args:?}: {r:?}");
            assert_eq!(r.out, "", "{grants:?}");
            assert!(r.err.contains("kapsel: ZWINGER_GRANTS: "), "{}", r.err);
            assert!(r.err.contains(want), "{grants:?}: want {want}: {}", r.err);
            assert!(r.err.contains("kapsel explain run:grants"), "{}", r.err);
            assert!(!marker.exists(), "{grants:?} {args:?} ran");
            assert!(!t.root.join("cwd/x.wasm").exists());
        }
        // The prompt too.
        let r = t.run_stdin(&env, &[], &format!("{script}\n"));
        assert_eq!(r.code, Some(78), "{grants:?}: {r:?}");
        assert!(!marker.exists());
        // ZWINGER_GRANTS alone (no profile name) is strict as well.
        if let Some(g) = grants {
            let r = t.run(&[("ZWINGER_GRANTS", g.as_str())], &["-c", &script]);
            assert_eq!(r.code, Some(78), "{grants:?}: {r:?}");
        }
    }
    // `explain` needs no grants.
    let r = t.run(&[("ZWINGER_PROFILE", "demo")], &["explain", "run:grants"]);
    assert_eq!(r.code, Some(0), "{r:?}");
    assert!(r.out.contains("ZWINGER_GRANTS"), "{}", r.out);
    // Control: the valid plan runs, check passes and compile writes.
    let plan = t.std_plan();
    let r = t.run(&[("ZWINGER_GRANTS", &plan)], &["-c", &script]);
    assert_eq!(r.code, Some(0), "{r:?}");
    assert!(marker.exists());
    let r = t.run(&[("ZWINGER_GRANTS", &plan)], &["check", "-c", &script]);
    assert_eq!(r.code, Some(0), "{r:?}");
}

/// Planted: deny_read and deny_write paths are refused by the host, also
/// inside a write grant; a read grant inside a deny_read path is the stated
/// exception. Control: the neighbours inside the same grant work.
#[test]
fn deny_read_and_deny_write_are_refused() {
    let t = Tree::new();
    let plan = t.plan(
        &["repo/sec/pub.txt"],
        &["repo"],
        &["repo/.env", "repo/sec"],
        &["repo/locked"],
    );
    let env = [("ZWINGER_GRANTS", plan.as_str())];
    let run = |s: String| t.run(&env, &["-c", &s]);
    for (script, reason) in [
        (
            cat(&t.p("repo/.env")),
            "denied by ZWINGER_GRANTS (deny_read)",
        ),
        (
            cat(&t.p("repo/sec/priv.txt")),
            "denied by ZWINGER_GRANTS (deny_read)",
        ),
        (
            format!("echo x > '{}'", t.p("repo/.env")),
            "denied by ZWINGER_GRANTS (deny_read)",
        ),
        (
            format!("echo x > '{}'", t.p("repo/locked/f.txt")),
            "denied by ZWINGER_GRANTS (deny_write)",
        ),
        (format!("rm -r '{}'", t.p("repo/locked")), "ZWINGER_GRANTS"),
        (
            format!("rm -r '{}'", t.p("repo")),
            "holds a path ZWINGER_GRANTS denies",
        ),
        (
            format!("cd '{}' && cat ../.env", t.p("repo/sec")),
            "deny_read",
        ),
    ] {
        let r = run(script.clone());
        assert_ne!(r.code, Some(0), "{script}: {r:?}");
        assert!(
            !r.out.contains("TOKEN") && !r.out.contains("priv"),
            "{script}: {r:?}"
        );
        assert!(r.err.contains(reason), "{script}: want {reason}: {}", r.err);
    }
    // The run error says kapsel cannot lift the denial.
    let r = run(cat(&t.p("repo/.env")));
    assert!(r.err.contains("error[run:grants]"), "{}", r.err);
    assert!(
        r.err.contains("the zwinger profile denies this path"),
        "{}",
        r.err
    );
    assert_eq!(
        std::fs::read_to_string(t.root.join("repo/.env")).unwrap(),
        "TOKEN=x\n"
    );
    assert_eq!(
        std::fs::read_to_string(t.root.join("repo/locked/f.txt")).unwrap(),
        "locked\n"
    );
    // Listings and recursive walks leave deny_read entries out.
    let r = run(format!("ls -a '{}'", t.p("repo")));
    assert_eq!(r.code, Some(0), "{r:?}");
    assert!(
        r.out.contains("ok.txt") && !r.out.contains(".env"),
        "{}",
        r.out
    );
    let r = run(format!("grep -r TOKEN '{}'", t.p("repo")));
    assert_eq!((r.code, r.out.as_str()), (Some(1), ""), "{r:?}");
    // Control: the rest of the write grant, a deny_write path read, and the
    // read grant inside the deny_read directory.
    for (script, want) in [
        (cat(&t.p("repo/ok.txt")), "ok\n"),
        (cat(&t.p("repo/locked/f.txt")), "locked\n"),
        (cat(&t.p("repo/sec/pub.txt")), "pub\n"),
        (
            format!("echo y > '{0}' && cat '{0}'", t.p("repo/new.txt")),
            "y\n",
        ),
    ] {
        let r = run(script.clone());
        assert_eq!(
            (r.code, r.out.as_str()),
            (Some(0), want),
            "{script}: {}",
            r.err
        );
    }
}

/// The key and cache carve-out applies under zwinger too: a grant inside
/// the key or cache directory is refused (exit 78).
#[test]
fn a_grant_inside_the_key_or_cache_directory_is_refused_under_zwinger() {
    let t = Tree::new();
    std::fs::create_dir_all(t.root.join("home/keys")).unwrap();
    std::fs::create_dir_all(t.root.join("home/cache")).unwrap();
    for (read, write) in [(vec!["home/keys"], vec![]), (vec![], vec!["home/cache"])] {
        let plan = t.plan(&read, &write, &[], &[]);
        let r = t.run(&[("ZWINGER_GRANTS", &plan)], &["-c", "echo ran"]);
        assert_eq!(r.code, Some(78), "{read:?} {write:?}: {r:?}");
        assert_eq!(r.out, "");
        assert!(r.err.contains("signing key or module cache"), "{}", r.err);
    }
    // A grant that contains them: they stay unreachable.
    let plan = t.plan(&[], &["home"], &[], &[]);
    let r = t.run(
        &[("ZWINGER_GRANTS", &plan)],
        &["-c", &format!("ls '{}'", t.p("home/keys"))],
    );
    assert_eq!((r.code, r.out.as_str()), (Some(2), ""), "{r:?}");
    assert!(
        r.err
            .contains("reserved for kapsel's signing key or module cache"),
        "{}",
        r.err
    );
}

/// The prompt takes the same grants as `-c`.
#[test]
fn the_prompt_takes_the_grants_from_zwinger() {
    let t = Tree::new();
    let plan = t.std_plan();
    let input = format!("{}\ncat local.txt\n", cat(&t.p("granted/a.txt")));
    let r = t.run_stdin(&[("ZWINGER_GRANTS", &plan)], &[], &input);
    assert_eq!(r.out, "granted\n", "{}", r.err);
    assert!(
        r.err.contains("local.txt: outside the session's grants"),
        "{}",
        r.err
    );
}

/// The help line of each rendered run error, after `= help: `.
fn help_lines(err: &str) -> Vec<&str> {
    err.lines()
        .filter_map(|l| l.split_once("= help: ").map(|(_, h)| h))
        .collect()
}

/// Planted: under zwinger, a refusal of a path outside the grants names the
/// zwinger profile and suggests no `--rw` / `--ro` (refused there), for a
/// built-in operand and for a redirect.
#[test]
fn under_zwinger_the_help_names_the_profile_and_not_the_flags() {
    let t = Tree::new();
    let plan = t.std_plan();
    for script in [
        cat(&t.p("secret/s.txt")),
        format!("echo x > '{}'", t.p("secret/new.txt")),
    ] {
        let r = t.run(&[("ZWINGER_GRANTS", &plan)], &["-c", &script]);
        assert_eq!(r.code, Some(1), "{script}: {r:?}");
        let helps = help_lines(&r.err);
        assert_eq!(helps.len(), 1, "{script}: {}", r.err);
        assert!(helps[0].contains("outside ZWINGER_GRANTS"), "{}", helps[0]);
        assert!(
            helps[0].contains("zwinger profile decides the grants"),
            "{}",
            helps[0]
        );
        assert!(
            !r.err.contains("--rw") && !r.err.contains("--ro"),
            "{}",
            r.err
        );
    }
}

/// Control: standalone, the same refusals keep suggesting `--rw` / `--ro`.
#[test]
fn standalone_the_help_still_suggests_the_flags() {
    let t = Tree::new();
    for script in [
        cat(&t.p("secret/s.txt")),
        format!("echo x > '{}'", t.p("secret/new.txt")),
    ] {
        let r = t.run(&[], &["-c", &script]);
        assert_eq!(r.code, Some(1), "{script}: {r:?}");
        let helps = help_lines(&r.err);
        assert_eq!(helps.len(), 1, "{script}: {}", r.err);
        assert!(helps[0].contains("`--rw DIR` / `--ro DIR`"), "{}", helps[0]);
        assert!(!r.err.contains("ZWINGER"), "{}", r.err);
    }
}

/// Planted: writes under deny_read are refused whatever the grants say: a
/// read grant or a write grant made inside a deny_read directory does not
/// make a write there possible. Control: a read through the read grant
/// exception still works.
#[test]
fn writes_under_deny_read_are_refused_whatever_the_grants() {
    let t = Tree::new();
    std::fs::create_dir_all(t.root.join("repo/sec/w")).unwrap();
    let plan = t.plan(
        &["repo/sec/pub.txt"],
        &["repo", "repo/sec/w"],
        &["repo/sec"],
        &[],
    );
    let env = [("ZWINGER_GRANTS", plan.as_str())];
    for target in ["repo/sec/pub.txt", "repo/sec/w/f.txt"] {
        let script = format!("echo x > '{}'", t.p(target));
        let r = t.run(&env, &["-c", &script]);
        assert_eq!(r.code, Some(1), "{script}: {r:?}");
        assert!(
            r.err.contains("denied by ZWINGER_GRANTS (deny_read)"),
            "{script}: {}",
            r.err
        );
    }
    assert_eq!(
        std::fs::read_to_string(t.root.join("repo/sec/pub.txt")).unwrap(),
        "pub\n"
    );
    assert!(!t.root.join("repo/sec/w/f.txt").exists());
    // Control.
    let r = t.run(&env, &["-c", &cat(&t.p("repo/sec/pub.txt"))]);
    assert_eq!((r.code, r.out.as_str()), (Some(0), "pub\n"), "{}", r.err);
}

/// Planted: the deny lists match by file identity as well as path: a hard
/// link to a deny_read file is not read, one to a deny_write file is not
/// written. Control: a file that is not linked to them is.
#[test]
fn the_deny_lists_match_by_file_identity() {
    let t = Tree::new();
    std::fs::hard_link(t.root.join("repo/.env"), t.root.join("repo/env-link")).unwrap();
    std::fs::hard_link(
        t.root.join("repo/locked/f.txt"),
        t.root.join("repo/locked-link"),
    )
    .unwrap();
    let plan = t.plan(&[], &["repo"], &["repo/.env"], &["repo/locked/f.txt"]);
    let env = [("ZWINGER_GRANTS", plan.as_str())];
    let r = t.run(&env, &["-c", &cat(&t.p("repo/env-link"))]);
    assert_eq!(r.code, Some(1), "{r:?}");
    assert!(!r.out.contains("TOKEN"), "{}", r.out);
    assert!(r.err.contains("deny_read"), "{}", r.err);
    let script = format!("echo x > '{}'", t.p("repo/locked-link"));
    let r = t.run(&env, &["-c", &script]);
    assert_eq!(r.code, Some(1), "{r:?}");
    assert!(r.err.contains("deny_write"), "{}", r.err);
    assert_eq!(
        std::fs::read_to_string(t.root.join("repo/locked/f.txt")).unwrap(),
        "locked\n"
    );
    // A listing leaves the link out like the deny_read file.
    let r = t.run(&env, &["-c", &format!("ls '{}'", t.p("repo"))]);
    assert!(!r.out.contains("env-link"), "{}", r.out);
    // Control.
    let r = t.run(&env, &["-c", &cat(&t.p("repo/ok.txt"))]);
    assert_eq!((r.code, r.out.as_str()), (Some(0), "ok\n"), "{}", r.err);
}

/// Planted: a deny path spelled in NFC also denies its NFD spelling (one
/// name on APFS), before anything exists there. Control: another name in
/// the same directory is written.
#[test]
fn the_nfd_spelling_of_a_deny_path_is_denied() {
    let t = Tree::new();
    // NFC: U+00E9 and U+00F1; NFD: e + U+0301 and n + U+0303.
    let plan = t.plan(&[], &["repo"], &["repo/caf\u{e9}"], &["repo/\u{f1}"]);
    let env = [("ZWINGER_GRANTS", plan.as_str())];
    for (name, reason) in [
        ("repo/cafe\u{301}", "deny_read"),
        ("repo/n\u{303}", "deny_write"),
    ] {
        let script = format!("echo x > '{}'", t.p(name));
        let r = t.run(&env, &["-c", &script]);
        assert_eq!(r.code, Some(1), "{script}: {r:?}");
        assert!(r.err.contains(reason), "{script}: {}", r.err);
    }
    let script = format!("echo x > '{}'", t.p("repo/cafe"));
    let r = t.run(&env, &["-c", &script]);
    assert_eq!(r.code, Some(0), "{r:?}");
}
