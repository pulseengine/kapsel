//! The sixth independent review of v0.3.0, through the binary: path
//! resolution and recursive walks hold a bounded number of descriptors
//! whatever the depth; the key files are denied by identity under any name;
//! recursive walks end on directory cycles; special files are not opened
//! by a copy.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const RESERVED: &str = "reserved for kapsel's signing key or module cache";

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `script` in `dir` with `KAPSEL_HOME=.kh`, a soft descriptor limit
/// of `nofile` when given, killed after `limit`.
fn run_with(dir: &Path, script: &str, nofile: Option<u64>, limit: Duration) -> Out {
    let mut c = Command::new(assert_cmd::cargo::cargo_bin("kapsel"));
    c.current_dir(dir)
        .env("KAPSEL_HOME", ".kh")
        .args(["-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(n) = nofile {
        // SAFETY: setrlimit is async-signal-safe; nothing else runs in the
        // child before exec.
        unsafe {
            c.pre_exec(move || {
                use rustix::process::{Resource, getrlimit, setrlimit};
                let mut l = getrlimit(Resource::Nofile);
                l.current = Some(n);
                setrlimit(Resource::Nofile, l).map_err(std::io::Error::from)
            });
        }
    }
    let mut child = c.spawn().unwrap();
    let start = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{script}: still running after {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let o = child.wait_with_output().unwrap();
    Out {
        code: o.status.code(),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

fn run(dir: &Path, script: &str) -> Out {
    run_with(dir, script, None, Duration::from_secs(120))
}

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    (t, root)
}

/// Built-ins work on a path 300 directories deep with a soft limit of 256
/// open descriptors: resolution holds the directory reached and its parent,
/// not one descriptor per component, and recursive walks hold one directory
/// per tree, not one per level.
#[test]
fn depth_is_not_bounded_by_the_descriptor_limit() {
    let (_t, root) = tmp();
    let deep = "a/".repeat(300);
    std::fs::create_dir_all(root.join(&deep)).unwrap();
    std::fs::write(root.join(format!("{deep}f")), "x\n").unwrap();
    let new = "m/".repeat(300);
    // The first run makes the key and cache; later runs use them.
    assert_eq!(run(&root, "true").code, Some(0));
    let cases: Vec<(String, String)> = vec![
        (format!("cat {deep}f"), "x\n".into()),
        ("grep -rc x a".into(), format!("{deep}f:1\n")),
        (
            "cp -r a b && cat b/".to_string() + &deep[2..] + "f",
            "x\n".into(),
        ),
        (format!("ls {deep}"), "f\n".into()),
        (format!("mkdir -p {new} && ls {new}"), String::new()),
        ("rm -r b && ls".into(), "a\nm\n".into()),
        ("rm -r m && ls".into(), "a\n".into()),
    ];
    for (script, want) in cases {
        let o = run_with(&root, &script, Some(256), Duration::from_secs(120));
        assert_eq!(o.code, Some(0), "{script}: {}", o.stderr);
        assert_eq!(o.stdout, want, "{script}: {}", o.stderr);
    }
    assert!(!root.join("b").exists());
}

/// The key files are denied by identity: a hard link to the secret or the
/// public key made anywhere in a grant can be neither read nor written.
#[test]
fn a_hard_link_to_a_key_file_is_denied() {
    let (_t, root) = tmp();
    assert_eq!(run(&root, "true").code, Some(0));
    let key = root.join(".kh/keys/kapsel.key");
    let public = root.join(".kh/keys/kapsel.pub");
    let (k0, p0) = (
        std::fs::read(&key).unwrap(),
        std::fs::read(&public).unwrap(),
    );
    std::fs::hard_link(&key, root.join("hk")).unwrap();
    std::fs::hard_link(&public, root.join("hp")).unwrap();
    for (script, operand) in [
        ("cat hk", "hk"),
        ("cp hk stolen", "hk"),
        ("echo x > hk", "hk"),
        ("cat hp", "hp"),
        ("echo x > hp", "hp"),
        ("echo x >> hp", "hp"),
    ] {
        let o = run(&root, script);
        assert_ne!(o.code, Some(0), "{script}: {}", o.stdout);
        let line = format!("kapsel: {operand}: {RESERVED}");
        assert!(
            o.stderr.lines().any(|l| l == line),
            "{script}: {}",
            o.stderr
        );
        assert!(!o.stdout.contains("PRIVATE"), "{script}");
    }
    assert!(!root.join("stolen").exists());
    assert_eq!(std::fs::read(&key).unwrap(), k0);
    assert_eq!(std::fs::read(&public).unwrap(), p0);
    // A listing leaves the links out, as it leaves out the key itself.
    let o = run(&root, "ls");
    assert_eq!(o.stdout, "", "{}", o.stderr);
}

/// `grep -R` through a directory whose symlinks lead back to it ends: the
/// loop is reported (GNU's warning) and skipped, and the files are found
/// once.
#[test]
fn grep_r_stops_at_directory_loops() {
    let (_t, root) = tmp();
    std::fs::create_dir(root.join("d")).unwrap();
    std::fs::write(root.join("d/f"), "x\n").unwrap();
    std::os::unix::fs::symlink(".", root.join("d/a")).unwrap();
    std::os::unix::fs::symlink(".", root.join("d/b")).unwrap();
    std::os::unix::fs::symlink("..", root.join("d/up")).unwrap();
    // (`d/up` is the top directory: its `d` is the loop.)
    let o = run_with(&root, "grep -Rc x d", None, Duration::from_secs(60));
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(o.stdout, "d/f:1\n");
    for l in ["d/a", "d/b", "d/up/d"] {
        let w = format!("grep: {l}: warning: recursive directory loop");
        assert!(o.stderr.lines().any(|x| x == w), "{l}: {}", o.stderr);
    }
    let o = run_with(&root, "grep -Rcs x d", None, Duration::from_secs(60));
    assert_eq!((o.code, o.stderr.as_str()), (Some(0), ""));
}

/// `cp -r` refuses a FIFO (or other special file) instead of opening it
/// (which would block), and `ls -l` shows its type.
#[test]
fn cp_r_refuses_special_files_and_ls_shows_their_type() {
    let (_t, root) = tmp();
    std::fs::create_dir(root.join("d")).unwrap();
    std::fs::write(root.join("d/f"), "x\n").unwrap();
    let st = Command::new("mkfifo")
        .args(["-m", "644"])
        .arg(root.join("d/p"))
        .status()
        .unwrap();
    assert!(st.success());
    let o = run_with(&root, "cp -r d e", None, Duration::from_secs(60));
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(
        o.stderr.contains("cannot copy special file"),
        "{}",
        o.stderr
    );
    let o = run(&root, "ls -l d/p");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(o.stdout.starts_with("prw-r--r-- "), "{}", o.stdout);
}
