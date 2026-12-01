//! The fourth independent review of v0.3.0, through the binary: no run can
//! reach kapsel's signing key or module cache, whatever the grants (the
//! current directory, `--rw`, `--ro`), and a key that others can read or
//! replace is not trusted. The runs here start in a directory that holds
//! `KAPSEL_HOME`, as a run from `$HOME` holds `~/.config/kapsel` and
//! `~/.cache/kapsel`.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const RESERVED: &str = "reserved for kapsel's signing key or module cache";
const ON_PATH: &str = "on the path to kapsel's signing key or module cache";

fn kapsel() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin("kapsel"))
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `args` in `dir` with `KAPSEL_HOME=.kh` (relative: under `dir`).
fn run_args(dir: &Path, args: &[&str]) -> Out {
    let o = kapsel()
        .current_dir(dir)
        .env("KAPSEL_HOME", ".kh")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Out {
        code: o.status.code(),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

fn run(dir: &Path, script: &str) -> Out {
    run_args(dir, &["-c", script])
}

/// A working directory with `.kh/keys` and `.kh/cache` made by a first run,
/// a file `f`, a directory `sub`, and symlinks into the key directory.
struct Home {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Home {
    fn new() -> Home {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::write(root.join("f"), "f\n").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        let o = run(&root, "echo first");
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        assert!(root.join(".kh/keys/kapsel.key").is_file());
        assert!(root.join(".kh/cache").is_dir());
        symlink(".kh/keys", root.join("klink")).unwrap();
        symlink(".kh", root.join("hlink")).unwrap();
        symlink(".kh/keys/kapsel.key", root.join("keylink")).unwrap();
        Home { _tmp: tmp, root }
    }

    fn key(&self) -> Vec<u8> {
        std::fs::read(self.root.join(".kh/keys/kapsel.key")).unwrap()
    }

    fn listing(&self, rel: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.root.join(rel))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}

/// Every built-in access to the key directory, the key, the cache, or a path
/// on the way to them fails with a `kapsel: <path>: <reason>` line, the key
/// stays byte-identical, and nothing is added to or removed from the key and
/// cache directories. Mutation: drop `is_denied` from `read_verdict` /
/// `write_verdict` in kapsel-host's grants.rs and every case reads, copies or
/// changes the key.
#[test]
fn no_run_reaches_the_key_or_the_cache() {
    let h = Home::new();
    let key = h.key();
    let keys = h.listing(".kh/keys");
    let cache = h.listing(".kh/cache");
    let cases: &[(&str, &str, &str)] = &[
        // script, operand in the refusal, reason
        ("wc -c .kh/keys/kapsel.key", ".kh/keys/kapsel.key", RESERVED),
        ("cat .kh/keys/kapsel.key", ".kh/keys/kapsel.key", RESERVED),
        (
            "sha256sum .kh/keys/kapsel.pub",
            ".kh/keys/kapsel.pub",
            RESERVED,
        ),
        (
            "base64 .kh/keys/kapsel.key",
            ".kh/keys/kapsel.key",
            RESERVED,
        ),
        (
            "cp .kh/keys/kapsel.key stolen",
            ".kh/keys/kapsel.key",
            RESERVED,
        ),
        ("rm .kh/keys/kapsel.key", ".kh/keys/kapsel.key", RESERVED),
        ("rm -rf .kh/keys", ".kh/keys", RESERVED),
        ("rm -r .kh/cache", ".kh/cache", RESERVED),
        ("rm -rf .kh", ".kh", ON_PATH),
        ("ls .kh/keys", ".kh/keys", RESERVED),
        ("ls -la .kh/cache", ".kh/cache", RESERVED),
        (
            "test -e .kh/keys/kapsel.key",
            ".kh/keys/kapsel.key",
            RESERVED,
        ),
        (
            "[ -f .kh/keys/kapsel.key ]",
            ".kh/keys/kapsel.key",
            RESERVED,
        ),
        ("cp f .kh/keys/", ".kh/keys/", RESERVED),
        (
            "cp f .kh/cache/planted.wasm",
            ".kh/cache/planted.wasm",
            RESERVED,
        ),
        ("mv f .kh/keys/kapsel.key", ".kh/keys/kapsel.key", RESERVED),
        ("mv .kh/keys k2", ".kh/keys", RESERVED),
        ("mv .kh/cache c2", ".kh/cache", RESERVED),
        ("mv .kh h2", ".kh", ON_PATH),
        ("mkdir -p .kh/keys/x", ".kh/keys/x", RESERVED),
        (
            "echo x > .kh/keys/kapsel.key",
            ".kh/keys/kapsel.key",
            RESERVED,
        ),
        (
            "echo x >> .kh/cache/planted.wasm",
            ".kh/cache/planted.wasm",
            RESERVED,
        ),
        ("cat < .kh/keys/kapsel.key", ".kh/keys/kapsel.key", RESERVED),
        ("cd .kh/keys", ".kh/keys", RESERVED),
        ("cat .kh/keys/*", ".kh/keys/*", RESERVED),
        // `..` and symlinks resolve to the same physical path
        (
            "cat sub/../.kh/keys/kapsel.key",
            "sub/../.kh/keys/kapsel.key",
            RESERVED,
        ),
        ("cat klink/kapsel.key", "klink/kapsel.key", RESERVED),
        ("cat keylink", "keylink", RESERVED),
        (
            "cat hlink/keys/kapsel.key",
            "hlink/keys/kapsel.key",
            RESERVED,
        ),
        ("rm -r hlink/keys", "hlink/keys", RESERVED),
        ("cp f klink/x", "klink/x", RESERVED),
        ("ls klink/", "klink/", RESERVED),
    ];
    for (script, operand, reason) in cases {
        let o = run(&h.root, script);
        assert_ne!(o.code, Some(0), "{script}: exit 0\n{}", o.stderr);
        let line = format!("kapsel: {operand}: {reason}");
        assert!(
            o.stderr.lines().any(|l| l == line),
            "{script}: no line {line:?} in\n{}",
            o.stderr
        );
        assert!(
            o.stderr
                .contains("never reachable from a run, whatever the grants"),
            "{script}: help\n{}",
            o.stderr
        );
        assert_eq!(h.key(), key, "{script}: the key changed");
        assert_eq!(h.listing(".kh/keys"), keys, "{script}: keys changed");
        // kapsel itself adds this script's module; nothing else changes.
        let now = h.listing(".kh/cache");
        assert!(cache.iter().all(|c| now.contains(c)), "{script}: {now:?}");
        assert!(
            now.iter().all(|n| n.len() == 69 && n.ends_with(".wasm")),
            "{script}: {now:?}"
        );
        assert!(!h.root.join("stolen").exists(), "{script}");
    }
}

/// Listings and walks leave the key and cache directories out, as if they
/// did not exist; a copy of their parent leaves them behind.
#[test]
fn listings_and_walks_leave_the_key_and_cache_out() {
    let h = Home::new();
    let o = run(&h.root, "ls -a .kh");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(o.stdout, ".\n..\n");
    let o = run(&h.root, "cp -r .kh copy && ls -a copy");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(o.stdout, ".\n..\n");
    // The public key's text is known; a recursive grep does not find it.
    let o = run(&h.root, "grep -rl kapsel . || echo none");
    assert!(!o.stdout.contains(".kh/"), "{}", o.stdout);
    let o = run(&h.root, "echo .kh/*");
    assert_eq!(o.stdout, ".kh/*\n");
}

/// A grant that is the key or cache directory, lies inside one, or reaches
/// one through a symlink is refused before anything runs (exit 78), and so
/// is a run whose working directory is inside one.
#[test]
fn a_grant_on_the_key_or_cache_is_refused() {
    let h = Home::new();
    for args in [
        ["--ro", ".kh/keys", "-c", "cat .kh/keys/kapsel.key"],
        ["--rw", ".kh/cache", "-c", "echo x > .kh/cache/planted.wasm"],
        ["--ro", "klink", "-c", "cat klink/kapsel.key"],
        ["--ro", "hlink/keys", "-c", "true"],
    ] {
        let o = run_args(&h.root, &args);
        assert_eq!(o.code, Some(78), "{args:?}: {}", o.stderr);
        assert!(
            o.stderr
                .contains("inside kapsel's signing key or module cache directory"),
            "{args:?}: {}",
            o.stderr
        );
        assert!(o.stdout.is_empty(), "{args:?}: {}", o.stdout);
    }
    // The working directory is granted read-write: inside the key
    // directory, the run is refused.
    let o = kapsel()
        .current_dir(h.root.join(".kh/keys"))
        .env("KAPSEL_HOME", h.root.join(".kh"))
        .args(["-c", "cat kapsel.key"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(78));
    assert!(o.stdout.is_empty());
    // A grant beside them still works.
    let o = run_args(&h.root, &["--ro", "sub", "-c", "ls sub"]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
}

/// An explicit `--key FILE` is denied as well.
#[test]
fn an_explicit_key_file_is_denied() {
    let h = Home::new();
    std::fs::copy(h.root.join(".kh/keys/kapsel.key"), h.root.join("my.key")).unwrap();
    std::fs::set_permissions(
        h.root.join("my.key"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let o = run_args(&h.root, &["--key", "my.key", "-c", "cat my.key"]);
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(
        o.stderr.contains(&format!("kapsel: my.key: {RESERVED}")),
        "{}",
        o.stderr
    );
    assert!(o.stdout.is_empty());
}

/// A secret key readable by group or others, or a key directory writable by
/// them, is not trusted: the run is refused with exit 78 and the key is not
/// replaced. Mutation: drop `check_key_file` / `check_key_dir` in
/// kapsel-seal's keys.rs and these runs exit 0.
#[test]
fn a_key_with_wide_permissions_is_not_trusted() {
    let h = Home::new();
    let key_path = h.root.join(".kh/keys/kapsel.key");
    let key = h.key();
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let o = run(&h.root, "echo x");
    assert_eq!(o.code, Some(78), "{}", o.stderr);
    assert!(
        o.stderr
            .contains("secret key is readable or writable by group or others (mode 644)"),
        "{}",
        o.stderr
    );
    assert!(o.stdout.is_empty());
    assert_eq!(h.key(), key);
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let dir = h.root.join(".kh/keys");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let o = run(&h.root, "echo y");
    assert_eq!(o.code, Some(78), "{}", o.stderr);
    assert!(
        o.stderr
            .contains("key directory is writable by group or others (mode 777)"),
        "{}",
        o.stderr
    );
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let o = run(&h.root, "echo z");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(o.stdout, "z\n");
    // A key made on first use has mode 0600 in a directory of mode 0700.
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&key_path), 0o600);
    assert_eq!(mode(&dir), 0o700);
}
