//! The ninth independent review of v0.3.0, through the binary: a run with
//! its own `$KAPSEL_HOME` cannot reach the default key and cache
//! directories under `$HOME`, which a later run without `$KAPSEL_HOME`
//! trusts; and a symlink on the way to a denied path is not removed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Out {
    code: Option<i32>,
    stderr: String,
}

/// Runs `script` in `dir` with `HOME=home` and, when given,
/// `KAPSEL_HOME=kh`.
fn run(dir: &Path, home: &Path, kh: Option<&Path>, script: &str) -> Out {
    let mut c = Command::new(assert_cmd::cargo::cargo_bin("kapsel"));
    c.current_dir(dir)
        .env("HOME", home)
        .env_remove("KAPSEL_HOME")
        // These tests are about the `$HOME` defaults; a set XDG variable
        // (as on CI runners) would move the key and cache elsewhere.
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME");
    if let Some(k) = kh {
        c.env("KAPSEL_HOME", k);
    }
    let o = c
        .args(["-c", script])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Out {
        code: o.status.code(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    (t, root)
}

/// A run with `KAPSEL_HOME=kh1`, started in `$HOME`, cannot write a key
/// into `$HOME/.config/kapsel/keys` or a module into `$HOME/.cache/kapsel`,
/// so a later run without `$KAPSEL_HOME` never signs with a planted key.
#[test]
fn the_default_key_and_cache_are_denied_under_another_kapsel_home() {
    let (_t, home) = tmp();
    let kh1 = home.join("kh1");
    std::fs::write(home.join("payload"), "PLANTED").unwrap();
    for script in [
        "mkdir -p .config/kapsel/keys",
        "mkdir -p .config/kapsel; mkdir .config/kapsel/keys",
        "mkdir -p .config/kapsel; mkdir stage; cp payload stage/kapsel.key; mv stage .config/kapsel/keys",
        "mkdir -p .config/kapsel; mkdir stage; cp payload stage/kapsel.key; mv stage .config/kapsel/KEYS",
        "mkdir -p .cache; mkdir .cache/kapsel",
        "mkdir -p .cache; echo x > .cache/kapsel",
    ] {
        let o = run(&home, &home, Some(&kh1), script);
        assert_ne!(o.code, Some(0), "{script}: {}", o.stderr);
        assert!(
            o.stderr
                .contains("reserved for kapsel's signing key or module cache"),
            "{script}: {}",
            o.stderr
        );
        // kapsel makes both before the script runs; nothing gets into them.
        for f in [".config/kapsel/keys", ".cache/kapsel"] {
            let n = std::fs::read_dir(home.join(f)).unwrap().count();
            assert_eq!(n, 0, "{script}: {f}");
        }
    }
    // A later default run makes its own key.
    let o = run(&home, &home, None, "true");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let key = std::fs::read(home.join(".config/kapsel/keys/kapsel.key")).unwrap();
    assert_ne!(key, b"PLANTED");
}

/// The default key directory, once it exists, is unreachable from a run
/// with another `$KAPSEL_HOME`.
#[test]
fn an_existing_default_key_is_unreachable_under_another_kapsel_home() {
    let (_t, home) = tmp();
    let o = run(&home, &home, None, "true");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let before = std::fs::read(home.join(".config/kapsel/keys/kapsel.key")).unwrap();
    let kh1 = home.join("kh1");
    for script in [
        "cat .config/kapsel/keys/kapsel.key",
        "cp .config/kapsel/keys/kapsel.key x",
        "echo x > .config/kapsel/keys/kapsel.key",
        "rm .config/kapsel/keys/kapsel.key",
        "rm -r .config/kapsel",
        "ls .config/kapsel/keys",
    ] {
        let o = run(&home, &home, Some(&kh1), script);
        assert_ne!(o.code, Some(0), "{script}: {}", o.stderr);
    }
    let after = std::fs::read(home.join(".config/kapsel/keys/kapsel.key")).unwrap();
    assert_eq!(before, after);
}

/// A symlink on the way to the denied key directory is refused by `rm`,
/// as a directory on that way is.
#[test]
fn rm_of_a_symlink_on_the_way_to_the_key_is_refused() {
    let (_t, root) = tmp();
    let w = root.join("w");
    std::fs::create_dir_all(w.join("real")).unwrap();
    std::os::unix::fs::symlink("real", w.join("lnk")).unwrap();
    let kh = w.join("lnk/kh");
    let o = run(&w, &root, Some(&kh), "rm lnk");
    assert_ne!(o.code, Some(0), "{}", o.stderr);
    assert!(
        o.stderr.contains("signing key or module cache"),
        "{}",
        o.stderr
    );
    assert!(
        w.join("lnk")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
}
