//! REQ-KS-074 and REQ-KS-075: `--no-cache` neither reads nor writes a stored
//! module, and kapsel uses no folder of its own that others can write to.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use assert_cmd::Command;

struct Dirs {
    _t: tempfile::TempDir,
    root: PathBuf,
}

impl Dirs {
    fn new() -> Self {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        for d in ["home", "work"] {
            std::fs::create_dir(root.join(d)).unwrap();
        }
        Dirs { _t: t, root }
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
    /// kapsel with `$KAPSEL_HOME` at `kh`.
    fn kapsel(&self, args: &[&str]) -> Output {
        self.with_env(&[("KAPSEL_HOME", &self.p("kh"))], args)
    }
    fn with_env(&self, env: &[(&str, &Path)], args: &[&str]) -> Output {
        let mut c = Command::cargo_bin("kapsel").unwrap();
        c.current_dir(self.p("work")).env_clear();
        for (k, v) in env {
            c.env(k, v);
        }
        c.args(args).output().unwrap()
    }
}

/// kapsel through `sh`, which sets the umask.
fn under_umask(d: &Dirs, umask: &str, kh: &str, args: &str) {
    let o = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("umask {umask}; exec \"$K\" {args}"))
        .env_clear()
        .env("K", assert_cmd::cargo::cargo_bin("kapsel"))
        .env("KAPSEL_HOME", d.p(kh))
        .env("HOME", d.p("home"))
        .current_dir(d.p("work"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

fn chmod(p: &Path, mode: u32) {
    std::fs::set_permissions(p, PermissionsExt::from_mode(mode)).unwrap();
}

/// Root may write where a mode forbids it: tests of such folders are skipped.
fn is_root(d: &Dirs) -> bool {
    std::fs::metadata(d.p("work")).unwrap().uid() == 0
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

/// Every file of the cache folder with its bytes and time of change.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .map(|r| r.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default();
    v.sort();
    v.into_iter()
        .map(|p: PathBuf| {
            let t = std::fs::metadata(&p).unwrap().modified().unwrap();
            (p.clone(), std::fs::read(&p).unwrap(), t)
        })
        .collect()
}

fn runs(o: &Output, out: &str) {
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert_eq!(String::from_utf8_lossy(&o.stdout), out, "{err}");
}

/// Exit 78, nothing run, and a message that names the folder and the remedy.
fn refused(o: &Output, folder: &Path) {
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(78), "{err}");
    assert!(o.stdout.is_empty(), "the script ran");
    assert!(err.contains(&*folder.to_string_lossy()), "{err}");
    assert!(err.contains("chmod go-w"), "{err}");
}

#[test]
fn no_cache_stores_nothing() {
    let d = Dirs::new();
    runs(&d.kapsel(&["--no-cache", "-c", "echo hi"]), "hi\n");
    assert!(files(&d.p("kh/cache")).is_empty());
    let o = d.kapsel(&["--no-cache", "compile", "-c", "echo hi", "-o", "o.wasm"]);
    runs(&o, "");
    assert!(d.p("work/o.wasm").is_file());
    assert!(files(&d.p("kh/cache")).is_empty());
    // Control: without the flag the module is stored.
    runs(&d.kapsel(&["-c", "echo hi"]), "hi\n");
    assert_eq!(files(&d.p("kh/cache")).len(), 1);
}

/// A stored entry that kapsel would remove (it is no module) stays as it
/// is: nobody read it.
#[test]
fn no_cache_does_not_read_a_stored_module() {
    let d = Dirs::new();
    runs(&d.kapsel(&["-c", "echo hi"]), "hi\n");
    let stored = files(&d.p("kh/cache"))[0].0.clone();
    std::fs::write(&stored, "planted").unwrap();
    let before = files(&d.p("kh/cache"));
    runs(&d.kapsel(&["--no-cache", "-c", "echo hi"]), "hi\n");
    assert_eq!(files(&d.p("kh/cache")), before);
    // Control: without the flag it is read, refused and replaced.
    runs(&d.kapsel(&["-c", "echo hi"]), "hi\n");
    assert_ne!(files(&d.p("kh/cache")), before);
}

#[test]
fn a_kapsel_home_others_can_write_to_is_refused() {
    let d = Dirs::new();
    let kh = d.p("kh");
    runs(&d.kapsel(&["-c", "echo hi"]), "hi\n");
    for m in [0o775, 0o757, 0o777] {
        chmod(&kh, m);
        refused(&d.kapsel(&["-c", "echo hi"]), &kh);
        // The key lies there too, so --no-cache is no way round.
        refused(&d.kapsel(&["--no-cache", "-c", "echo hi"]), &kh);
        let c = ["compile", "-c", "echo hi", "-o", "o.wasm"];
        refused(&d.kapsel(&c), &kh);
        assert!(!d.p("work/o.wasm").exists());
    }
    // Others may read it.
    chmod(&kh, 0o755);
    runs(&d.kapsel(&["-c", "echo hi"]), "hi\n");
}

#[test]
fn a_cache_folder_others_can_write_to_is_refused_unless_unused() {
    let d = Dirs::new();
    let cache = d.p("kh/cache");
    runs(&d.kapsel(&["-c", "echo hi"]), "hi\n");
    chmod(&cache, 0o777);
    let before = files(&cache);
    refused(&d.kapsel(&["-c", "echo hi"]), &cache);
    assert_eq!(files(&cache), before);
    runs(&d.kapsel(&["--no-cache", "-c", "echo hi"]), "hi\n");
    assert_eq!(files(&cache), before);
}

/// With a key from elsewhere and no cache, nothing in KAPSEL_HOME is used.
#[test]
fn an_unused_kapsel_home_is_not_checked() {
    let d = Dirs::new();
    let kh = d.p("kh");
    runs(&d.kapsel(&["-c", "echo hi"]), "hi\n");
    let key = d.p("k.key");
    std::fs::copy(kh.join("keys/kapsel.key"), &key).unwrap();
    chmod(&key, 0o600);
    chmod(&kh, 0o777);
    let k = key.to_str().unwrap();
    refused(&d.kapsel(&["--key", k, "-c", "echo hi"]), &kh);
    runs(
        &d.kapsel(&["--key", k, "--no-cache", "-c", "echo hi"]),
        "hi\n",
    );
}

#[test]
fn the_default_folders_are_checked_too() {
    let d = Dirs::new();
    let home = d.p("home");
    let run = |args: &[&str]| d.with_env(&[("HOME", &home)], args);
    runs(&run(&["-c", "echo hi"]), "hi\n");
    for f in [".config/kapsel", ".cache/kapsel"] {
        chmod(&home.join(f), 0o770);
        refused(&run(&["-c", "echo hi"]), &home.join(f));
        chmod(&home.join(f), 0o700);
    }
    runs(&run(&["-c", "echo hi"]), "hi\n");
}

/// Whatever the umask, the folders kapsel makes pass its own check. The
/// folders above them are not its own and keep the umask's mode.
#[test]
fn folders_kapsel_makes_are_its_users_only() {
    let d = Dirs::new();
    let compile = "compile -c 'echo hi' -o o.wasm";
    for (above, args) in [("a", "-c 'echo hi'"), ("b", compile)] {
        let kh = format!("{above}/tools/kh");
        for _ in 0..2 {
            under_umask(&d, "000", &kh, args);
        }
        for f in ["", "keys", "cache"] {
            assert_eq!(mode(&d.p(&kh).join(f)), 0o700, "{kh}/{f}");
        }
        for f in [above, &format!("{above}/tools")] {
            assert_eq!(mode(&d.p(f)), 0o777, "{f}");
        }
    }
}

/// A script on standard input in a refused folder does not run, and the exit
/// status says so.
#[test]
fn a_refused_folder_fails_a_script_on_stdin() {
    let d = Dirs::new();
    let kh = d.p("kh");
    runs(&d.kapsel(&["-c", "echo hi"]), "hi\n");
    chmod(&kh, 0o777);
    let o = Command::cargo_bin("kapsel")
        .unwrap()
        .current_dir(d.p("work"))
        .env_clear()
        .env("KAPSEL_HOME", &kh)
        .write_stdin("echo hi\necho ho\n")
        .output()
        .unwrap();
    refused(&o, &kh);
}

/// Both folders exist before a script runs, used or not.
#[test]
fn a_folder_that_cannot_be_made_stops_the_run() {
    let d = Dirs::new();
    if is_root(&d) {
        return;
    }
    runs(&d.kapsel(&["-c", "echo hi"]), "hi\n");
    let key = d.p("k.key");
    std::fs::copy(d.p("kh/keys/kapsel.key"), &key).unwrap();
    chmod(&key, 0o600);
    let run = |home: &str, script: &str| {
        let args = ["--key", key.to_str().unwrap(), "--no-cache", "-c", script];
        d.with_env(&[("KAPSEL_HOME", &d.p(home))], &args)
    };
    // A link to a missing folder, whose name has two spellings on APFS.
    std::os::unix::fs::symlink("\u{b5}d", d.p("work/home")).unwrap();
    std::fs::create_dir(d.p("work/other")).unwrap();
    let o = run("work/home", "mkdir \u{3bc}d; mv other \u{3bc}d/keys");
    assert_eq!(o.status.code(), Some(78));
    assert!(d.p("work/other").exists(), "the script ran");
    // A folder kapsel may not write to.
    std::fs::create_dir(d.p("ro")).unwrap();
    chmod(&d.p("ro"), 0o500);
    let o = run("ro/kh", "echo hi");
    chmod(&d.p("ro"), 0o700);
    assert_eq!((o.status.code(), &o.stdout[..]), (Some(78), &b""[..]));
    // Only the cache folder cannot be made.
    std::fs::create_dir_all(d.p("half/keys")).unwrap();
    chmod(&d.p("half"), 0o500);
    let o = run("half", "echo hi");
    chmod(&d.p("half"), 0o700);
    assert_eq!((o.status.code(), &o.stdout[..]), (Some(78), &b""[..]));
    runs(&run("half", "echo hi"), "hi\n");
}

/// A name that is taken but leads to no folder is no folder either.
#[test]
fn something_else_in_place_of_a_folder_stops_the_run() {
    let d = Dirs::new();
    runs(&d.kapsel(&["-c", "echo hi"]), "hi\n");
    let key = d.p("k.key");
    std::fs::copy(d.p("kh/keys/kapsel.key"), &key).unwrap();
    chmod(&key, 0o600);
    let run = |home: &str| {
        let args = [
            "--key",
            key.to_str().unwrap(),
            "--no-cache",
            "-c",
            "echo hi",
        ];
        d.with_env(&[("KAPSEL_HOME", &d.p(home))], &args)
    };
    for (home, missing, there) in [("a", "keys", "cache"), ("b", "cache", "keys")] {
        std::fs::create_dir_all(d.p(home).join(there)).unwrap();
        let at = d.p(home).join(missing);
        // A link to a missing folder, then a file.
        std::os::unix::fs::symlink(d.p("work/none"), &at).unwrap();
        let o = run(home);
        assert_eq!((o.status.code(), &o.stdout[..]), (Some(78), &b""[..]));
        std::fs::remove_file(&at).unwrap();
        std::fs::write(&at, "").unwrap();
        let o = run(home);
        assert_eq!((o.status.code(), &o.stdout[..]), (Some(78), &b""[..]));
        // Control: a link to a folder is one.
        std::fs::remove_file(&at).unwrap();
        std::fs::create_dir_all(d.p("real")).unwrap();
        std::os::unix::fs::symlink(d.p("real"), &at).unwrap();
        runs(&run(home), "hi\n");
    }
    // KAPSEL_HOME is a file, or a folder kapsel may not look into.
    std::fs::write(d.p("file"), "").unwrap();
    let o = run("file");
    assert_eq!((o.status.code(), &o.stdout[..]), (Some(78), &b""[..]));
    if is_root(&d) {
        return;
    }
    chmod(&d.p("a"), 0);
    let o = run("a");
    chmod(&d.p("a"), 0o700);
    assert_eq!((o.status.code(), &o.stdout[..]), (Some(78), &b""[..]));
}

/// `~/.config` and `~/.cache` are not kapsel's own.
#[test]
fn the_shared_default_folders_keep_the_umask() {
    let d = Dirs::new();
    let home = d.p("home");
    let o = std::process::Command::new("/bin/sh")
        .args(["-c", "umask 022; exec \"$K\" -c 'echo hi'"])
        .env_clear()
        .env("K", assert_cmd::cargo::cargo_bin("kapsel"))
        .env("HOME", &home)
        .current_dir(d.p("work"))
        .output()
        .unwrap();
    runs(&o, "hi\n");
    for (f, m) in [
        (".config", 0o755),
        (".config/kapsel", 0o700),
        (".cache", 0o755),
        (".cache/kapsel", 0o700),
    ] {
        assert_eq!(mode(&home.join(f)), m, "{f}");
    }
}

/// With `$KAPSEL_HOME` set, the default folders exist before the script runs
/// too, and are refused under every spelling.
#[test]
fn default_folders_exist_before_a_run_with_kapsel_home_set() {
    let d = Dirs::new();
    let kh = d.p("kh");
    let (config, cache) = (d.p("work/\u{b5}a"), d.p("work/\u{b5}b"));
    std::fs::create_dir(d.p("work/other")).unwrap();
    for (var, at, own) in [
        ("XDG_CONFIG_HOME", &config, "kapsel/keys"),
        ("XDG_CACHE_HOME", &cache, "kapsel"),
    ] {
        let run = |s: &str| d.with_env(&[("KAPSEL_HOME", &kh), (var, at)], &["-c", s]);
        runs(&run("echo hi"), "hi\n");
        assert_eq!(mode(&at.join(own)), 0o700, "{var}");
        assert!(files(&at.join(own)).is_empty(), "{var}");
        let name = at.file_name().unwrap().to_str().unwrap();
        for to in [name.to_owned(), name.replace('\u{b5}', "\u{3bc}")] {
            let o = run(&format!("mv other {to}/{own}/x"));
            assert_ne!(o.status.code(), Some(0), "{var} {to}");
            // Where the other spelling is another name, nothing has it.
            if d.p("work").join(&to).exists() {
                let err = String::from_utf8_lossy(&o.stderr);
                assert!(err.contains("signing key"), "{var} {to}: {err}");
            }
            assert!(d.p("work/other").exists(), "{var} {to}");
        }
    }
    // One that leads to no folder, or cannot be made, stops the run.
    std::os::unix::fs::symlink("\u{b5}c", d.p("work/link")).unwrap();
    std::fs::write(d.p("file"), "").unwrap();
    for (var, at) in [
        ("XDG_CONFIG_HOME", d.p("work/link")),
        ("XDG_CACHE_HOME", d.p("work/link")),
        ("HOME", d.p("work/link")),
        ("HOME", d.p("file")),
    ] {
        let env = [("KAPSEL_HOME", kh.as_path()), (var, at.as_path())];
        let o = d.with_env(&env, &["-c", "mv other \u{3bc}c"]);
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(78), "{var} {at:?}: {err}");
        assert!(
            err.contains(at.to_str().unwrap()),
            "names the folder: {err}"
        );
        assert!(d.p("work/other").exists(), "{var} {at:?}");
    }
}

/// The message names the folder, the reason and the variable to change.
#[test]
fn a_refused_default_folder_is_explained() {
    let d = Dirs::new();
    let (kh, home) = (d.p("kh"), d.p("home"));
    std::fs::write(d.p("file"), "").unwrap();
    std::os::unix::fs::symlink(d.p("none"), d.p("link")).unwrap();
    std::fs::create_dir(d.p("shut")).unwrap();
    let check = |env: &[(&str, &Path)], folder: &Path, why: &str, way: &str| {
        let o = d.with_env(env, &["-c", "echo hi"]);
        assert_eq!((o.status.code(), &o.stdout[..]), (Some(78), &b""[..]));
        let err = String::from_utf8_lossy(&o.stderr);
        for part in [folder.to_str().unwrap(), why, way] {
            assert!(err.contains(part), "no `{part}` in: {err}");
        }
    };
    let null = Path::new("/dev/null");
    let way = "; repair it, or set HOME to a folder kapsel may read\n";
    let keys = ".config/kapsel/keys";
    let env = [("KAPSEL_HOME", kh.as_path()), ("HOME", null)];
    check(&env, &null.join(keys), "Not a directory", way);
    let link = d.p("link");
    let env = [("KAPSEL_HOME", kh.as_path()), ("HOME", &link)];
    check(&env, &link.join(keys), "a link to nothing", way);
    if !is_root(&d) {
        let shut = d.p("shut");
        chmod(&shut, 0);
        let env = [("KAPSEL_HOME", kh.as_path()), ("HOME", &shut)];
        check(&env, &shut.join(keys), "Permission denied", way);
        chmod(&shut, 0o700);
    }
    // Another variable than HOME puts the folder there.
    let file = d.p("file");
    for (var, at) in [
        ("XDG_CONFIG_HOME", "kapsel/keys"),
        ("XDG_CACHE_HOME", "kapsel"),
    ] {
        let env = [("KAPSEL_HOME", kh.as_path()), ("HOME", &home), (var, &file)];
        let way = format!("; repair it, or set {var} to a folder kapsel may read\n");
        check(&env, &file.join(at), "Not a directory", &way);
    }
    // The run's own folders must be writable too.
    let way = "; repair it, or set KAPSEL_HOME to a folder kapsel may read and write\n";
    let env = [("KAPSEL_HOME", file.as_path()), ("HOME", &home)];
    check(&env, &file.join("keys"), "Not a directory", way);
    let way = "; repair it, or set HOME to a folder kapsel may read and write\n";
    check(&[("HOME", null)], &null.join(keys), "Not a directory", way);
    // The variable the folder comes from, also where another one has the same
    // or a longer value, or one that kapsel ignores.
    let way = "; repair it, or set HOME to a folder kapsel may read\n";
    let home = d.p("home2");
    let (config, cache) = (home.join(".config"), home.join(".cache"));
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(&config, "").unwrap();
    let folder = home.join(keys);
    let env = [("KAPSEL_HOME", home.as_path()), ("HOME", &home)];
    check(&env, &folder, "Not a directory", way);
    let env = [("KAPSEL_HOME", kh.as_path()), ("HOME", &home)];
    check(
        &[env[0], env[1], ("XDG_CACHE_HOME", &home)],
        &folder,
        "Not a directory",
        way,
    );
    let ignored = Path::new("../home2/.config");
    check(
        &[env[0], env[1], ("XDG_CONFIG_HOME", ignored)],
        &folder,
        "Not a directory",
        way,
    );
    // The folder itself is the link.
    std::fs::remove_file(&config).unwrap();
    std::os::unix::fs::symlink(d.p("none"), cache.join("kapsel")).unwrap();
    check(&env, &cache.join("kapsel"), "a link to nothing", way);
}

/// Where kapsel may not write, a default folder may stay missing with
/// `$KAPSEL_HOME` set, and scripts still cannot create it.
#[test]
fn a_home_kapsel_may_not_write_to_does_not_stop_the_run() {
    let d = Dirs::new();
    if is_root(&d) {
        return;
    }
    let kh = d.p("kh");
    let home = d.p("work/ro");
    std::fs::create_dir_all(d.p("work/other/.config")).unwrap();
    std::fs::create_dir(&home).unwrap();
    chmod(&home, 0o500);
    let run =
        |home: &Path, s: &str| d.with_env(&[("KAPSEL_HOME", &kh), ("HOME", home)], &["-c", s]);
    runs(&run(&home, "echo hi"), "hi\n");
    runs(&run(&home.join("none"), "echo hi"), "hi\n");
    // No folder at all: `/` belongs to root.
    runs(&run(Path::new("/nonexistent-kapsel"), "echo hi"), "hi\n");
    runs(&run(Path::new(""), "echo hi"), "hi\n");
    // No command changes it or anything in it.
    let one_name = d.p("work/RO").exists();
    for s in [
        "mkdir ro/.config",
        "mkdir -p ro/.config/kapsel/keys",
        "mv other/.config ro/.config",
        "cp -r other/.config ro/.config",
        "cp -r other/. ro",
        "mv ro gone",
        "mv RO gone",
        "rm -r ro",
        "mv ro gone; mv other ro",
        "rm -r ro; mkdir -p ro/.config/kapsel/keys",
    ] {
        let o = run(&home, s);
        assert_eq!(o.status.code(), Some(1), "{s}");
        assert_eq!(mode(&home), 0o500, "{s}");
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0, "{s}");
        assert!(!d.p("work/gone").exists(), "{s}");
        // Control: on another folder it works, if `RO` is a name of it.
        if s.contains("RO") && !one_name {
            continue;
        }
        let c = Dirs::new();
        std::fs::create_dir_all(c.p("work/other/.config")).unwrap();
        std::fs::create_dir(c.p("work/rw")).unwrap();
        runs(
            &c.kapsel(&["-c", &s.replace("ro", "rw").replace("RO", "RW")]),
            "",
        );
    }
    // A link in it that leads to no folder.
    chmod(&home, 0o700);
    std::os::unix::fs::symlink(d.p("work/none"), home.join(".config")).unwrap();
    chmod(&home, 0o500);
    let o = run(&home, "mv other none");
    assert_eq!(o.status.code(), Some(78));
    assert!(d.p("work/other").exists());
    chmod(&home, 0o700);
    std::fs::remove_file(home.join(".config")).unwrap();
    chmod(&home, 0o500);
    // The run's own folders must exist all the same.
    let key = kh.join("keys/kapsel.key");
    let args = [
        "--key",
        key.to_str().unwrap(),
        "--no-cache",
        "-c",
        "echo hi",
    ];
    let o = d.with_env(&[("HOME", &home)], &args);
    assert_eq!(o.status.code(), Some(78));
    // A folder kapsel may not look into stops the run.
    chmod(&home, 0);
    let o = run(&home, "echo hi");
    chmod(&home, 0o700);
    assert_eq!((o.status.code(), &o.stdout[..]), (Some(78), &b""[..]));
}
