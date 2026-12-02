//! The eighth independent review of v0.3.0, through the binary: the key
//! directory, the module cache and a `--key` file are reserved under every
//! spelling a case-insensitive file system treats as the same name, whether
//! or not they exist yet; kapsel creates the key and cache directories
//! before a run starts, also under `--key`; a key directory or key file
//! owned by another user is not used.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const RESERVED: &str = "reserved for kapsel's signing key or module cache";

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `script` in `dir` with `KAPSEL_HOME=home`, with `--key key` when
/// given.
fn run(dir: &Path, home: &Path, key: Option<&Path>, script: &str) -> Out {
    let mut c = Command::new(assert_cmd::cargo::cargo_bin("kapsel"));
    c.current_dir(dir).env("KAPSEL_HOME", home);
    if let Some(k) = key {
        c.arg("--key").arg(k);
    }
    let o = c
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

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    (t, root)
}

/// A secret key file made by kapsel under `home`, its bytes.
fn new_key(root: &Path, home: &str) -> Vec<u8> {
    let h = root.join(home);
    let o = run(root, &h, None, "true");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    std::fs::read(h.join("keys/kapsel.key")).unwrap()
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// A run under `--key` cannot create the default key directory under
/// another case spelling by renaming a prepared directory onto it, so a
/// later run without `--key` never loads a key the script chose.
#[test]
fn a_key_directory_planted_under_another_case_is_never_used() {
    let (_t, root) = tmp();
    let w = root.join("w");
    let kh = w.join("kh");
    std::fs::create_dir_all(&kh).unwrap();
    std::fs::write(w.join("k.pem"), new_key(&root, "t")).unwrap();
    std::fs::set_permissions(w.join("k.pem"), PermissionsExt::from_mode(0o600)).unwrap();
    let chosen = new_key(&root, "other");
    std::fs::write(w.join("payload"), &chosen).unwrap();
    // A file of mode 0600 in the grant, which the script may move.
    std::fs::write(w.join(".hist"), "data").unwrap();
    std::fs::set_permissions(w.join(".hist"), PermissionsExt::from_mode(0o600)).unwrap();

    let o = run(
        &w,
        &kh,
        Some(Path::new("k.pem")),
        "mkdir stage; mv .hist stage/kapsel.key; cat payload > stage/kapsel.key\n\
         mv stage kh/KEYS; echo \"mv=$?\"\n\
         mkdir kh/Keys; echo \"mkdir=$?\"",
    );
    assert!(o.stdout.contains("mv=1"), "{}{}", o.stdout, o.stderr);
    assert!(o.stdout.contains("mkdir=1"), "{}{}", o.stdout, o.stderr);
    assert!(
        o.stderr.contains(&format!("kapsel: kh/KEYS: {RESERVED}")),
        "{}",
        o.stderr
    );
    assert!(
        o.stderr.contains(&format!("kapsel: kh/Keys: {RESERVED}")),
        "{}",
        o.stderr
    );
    // kapsel made the key directory (0700, empty) and the cache before the
    // run; nothing else appeared beside them.
    assert_eq!(names(&kh), ["cache", "keys"]);
    let mode = std::fs::metadata(kh.join("keys"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);
    assert!(names(&kh.join("keys")).is_empty());
    assert!(w.join("stage/kapsel.key").exists());

    // A later run without --key creates and uses its own key.
    let o = run(&w, &kh, None, "echo ok");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let used = std::fs::read(kh.join("keys/kapsel.key")).unwrap();
    assert_ne!(used, chosen, "the key in use is the one the script chose");
}

/// The operations of one check: the script line, and the operand the
/// refusal names.
fn ops(v: &str) -> Vec<(String, String)> {
    vec![
        (format!("cat {v}"), v.to_string()),
        (format!("echo x > {v}"), v.to_string()),
        (format!("echo x > {v}/f"), format!("{v}/f")),
        (format!("cp payload {v}/f"), format!("{v}/f")),
        (format!("cp payload {v}"), v.to_string()),
        (format!("cp -r stage {v}/s2"), format!("{v}/s2")),
        (format!("cp -r stage {v}"), v.to_string()),
        (format!("mkdir {v}"), v.to_string()),
        (format!("mkdir {v}/d"), format!("{v}/d")),
        (format!("mkdir -p {v}/d/e"), format!("{v}/d/e")),
        (format!("mv stage {v}"), v.to_string()),
        (format!("mv stage {v}/s"), format!("{v}/s")),
        (format!("ls {v}"), v.to_string()),
        (format!("test -e {v}"), v.to_string()),
    ]
}

/// Runs every operation on every variant in one script and checks that
/// each failed with the reserved refusal naming its operand, on the stderr
/// of that operation alone (a marker line on stderr precedes each).
fn check_variants(w: &Path, kh: &Path, key: Option<&Path>, variants: &[&str]) {
    let mut script = String::new();
    let mut expect = Vec::new();
    for v in variants {
        for (i, (line, operand)) in ops(v).into_iter().enumerate() {
            let tag = format!("{v}#{i}");
            script.push_str(&format!(
                "echo \"@@{tag}\" >&2; {line}; echo \"{tag} $?\"\n"
            ));
            expect.push((tag, line, operand));
        }
    }
    let o = run(w, kh, key, &script);
    for (tag, line, operand) in expect {
        let rc = o
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{tag} ")))
            .unwrap_or_else(|| panic!("{line}: no status\n{}{}", o.stdout, o.stderr));
        assert_ne!(rc, "0", "{line}: succeeded\n{}", o.stderr);
        let marker = format!("@@{tag}\n");
        let own = o
            .stderr
            .split_once(&marker)
            .map(|(_, rest)| rest.split("@@").next().unwrap_or(""))
            .unwrap_or_else(|| panic!("{line}: no marker\n{}", o.stderr));
        // The first line is the operation's own; a report of the run's
        // errors may follow the last one.
        assert_eq!(
            own.lines().next().unwrap_or(""),
            format!("kapsel: {operand}: {RESERVED}"),
            "{line}: not refused as reserved"
        );
    }
}

/// Case variants of the key directory, the cache, a key file and a
/// `--key` file are reserved for every operation: when the directories
/// exist with their contents, and when kapsel created them only for this
/// run (`--key`, a fresh `KAPSEL_HOME`). Nothing reaches the disk.
#[test]
fn case_variants_of_the_denied_paths_are_reserved() {
    let variants = [
        "kh/KEYS",
        "kh/Keys",
        "kh/CACHE",
        "kh/Cache",
        "kh/KEYS/Kapsel.Key",
        "kh/keys/KAPSEL.KEY",
        "KH/KEYS",
        "kh/\u{212A}EYS",
    ];
    let (_t, root) = tmp();

    // The directories exist, with a key and a cached module.
    let w = root.join("a");
    let kh = w.join("kh");
    std::fs::create_dir_all(w.join("stage")).unwrap();
    std::fs::write(w.join("stage/f"), "s").unwrap();
    std::fs::write(w.join("payload"), "p").unwrap();
    let o = run(&w, &kh, None, "echo hi");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let key = std::fs::read(kh.join("keys/kapsel.key")).unwrap();
    check_variants(&w, &kh, None, &variants);
    assert_eq!(names(&kh), ["cache", "keys"]);
    assert_eq!(names(&kh.join("keys")), ["kapsel.key", "kapsel.pub"]);
    assert_eq!(std::fs::read(kh.join("keys/kapsel.key")).unwrap(), key);
    assert!(w.join("stage/f").exists());

    // Under --key with a fresh KAPSEL_HOME: kapsel creates both directories
    // before the run; the --key file is reserved under another case too.
    let w = root.join("b");
    let kh = w.join("kh");
    std::fs::create_dir_all(w.join("stage")).unwrap();
    std::fs::write(w.join("stage/f"), "s").unwrap();
    std::fs::write(w.join("payload"), "p").unwrap();
    std::fs::write(w.join("k.pem"), new_key(&root, "t")).unwrap();
    std::fs::set_permissions(w.join("k.pem"), PermissionsExt::from_mode(0o600)).unwrap();
    let mut all = variants.to_vec();
    all.push("K.PEM");
    check_variants(&w, &kh, Some(Path::new("k.pem")), &all);
    assert_eq!(names(&kh), ["cache", "keys"]);
    assert!(names(&kh.join("keys")).is_empty());
    assert!(w.join("stage/f").exists());
    // The listing of KAPSEL_HOME leaves both out.
    let o = run(&w, &kh, Some(Path::new("k.pem")), "ls kh; echo \"rc=$?\"");
    assert_eq!(o.stdout.trim(), "rc=0", "{}", o.stderr);
}

/// kapsel creates the key directory (mode 0700) and the cache directory
/// before a run under --key, and refuses (exit 78) a --key file or key
/// directory not owned by the current user. Ownership by another user is
/// only testable as root; this checks the creation and that an owned key
/// is accepted.
#[test]
fn key_and_cache_directories_exist_before_a_run() {
    let (_t, root) = tmp();
    let w = root.join("w");
    std::fs::create_dir_all(&w).unwrap();
    std::fs::write(w.join("k.pem"), new_key(&root, "t")).unwrap();
    std::fs::set_permissions(w.join("k.pem"), PermissionsExt::from_mode(0o600)).unwrap();
    let kh = root.join("fresh/home");
    let o = run(&w, &kh, Some(Path::new("k.pem")), "true");
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let md = std::fs::metadata(kh.join("keys")).unwrap();
    assert!(md.is_dir());
    assert_eq!(md.permissions().mode() & 0o777, 0o700);
    assert!(kh.join("cache").is_dir());
    assert!(names(&kh.join("keys")).is_empty());
}
