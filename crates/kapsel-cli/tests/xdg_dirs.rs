//! REQ-KS-069: without KAPSEL_HOME, the signing key and the module cache
//! follow XDG_CONFIG_HOME and XDG_CACHE_HOME (absolute values only), and the
//! XDG locations stay outside every grant like the $HOME defaults.

use std::path::{Path, PathBuf};

use assert_cmd::Command;

struct Dirs {
    _t: tempfile::TempDir,
    root: PathBuf,
}

impl Dirs {
    fn new() -> Self {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        for d in ["home", "xdg-config", "xdg-cache", "kapsel-home", "work"] {
            std::fs::create_dir(root.join(d)).unwrap();
        }
        Dirs { _t: t, root }
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
    fn kapsel(&self, env: &[(&str, &Path)], args: &[&str]) -> std::process::Output {
        let mut c = Command::cargo_bin("kapsel").unwrap();
        c.current_dir(self.p("work")).env_clear();
        for (k, v) in env {
            c.env(k, v);
        }
        c.args(args).output().unwrap()
    }
}

fn wasm_count(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|r| {
            r.filter(|e| {
                e.as_ref()
                    .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "wasm"))
            })
            .count()
        })
        .unwrap_or(0)
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn xdg_dirs_hold_the_key_and_the_cache_when_kapsel_home_is_unset() {
    let d = Dirs::new();
    let (home, cfg, cache) = (d.p("home"), d.p("xdg-config"), d.p("xdg-cache"));
    let o = d.kapsel(
        &[
            ("HOME", &home),
            ("XDG_CONFIG_HOME", &cfg),
            ("XDG_CACHE_HOME", &cache),
        ],
        &["-c", "echo hi"],
    );
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "hi\n");
    assert!(cfg.join("kapsel/keys/kapsel.key").is_file());
    assert!(wasm_count(&cache.join("kapsel")) >= 1);
    // The defaults a run without the XDG variables trusts exist, and are empty.
    for f in [".config/kapsel/keys", ".cache/kapsel"] {
        assert_eq!(entries(&home.join(f)), 0, "{f}");
    }
}

#[test]
fn relative_xdg_values_are_ignored() {
    let d = Dirs::new();
    let home = d.p("home");
    let o = d.kapsel(
        &[
            ("HOME", &home),
            ("XDG_CONFIG_HOME", Path::new("rel-config")),
            ("XDG_CACHE_HOME", Path::new("rel-cache")),
        ],
        &["-c", "echo hi"],
    );
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(home.join(".config/kapsel/keys/kapsel.key").is_file());
    assert!(wasm_count(&home.join(".cache/kapsel")) >= 1);
    assert!(!d.p("work/rel-config").exists());
    assert!(!d.p("work/rel-cache").exists());
}

#[test]
fn kapsel_home_wins_over_xdg() {
    let d = Dirs::new();
    let (home, cfg, cache, kh) = (
        d.p("home"),
        d.p("xdg-config"),
        d.p("xdg-cache"),
        d.p("kapsel-home"),
    );
    let o = d.kapsel(
        &[
            ("HOME", &home),
            ("XDG_CONFIG_HOME", &cfg),
            ("XDG_CACHE_HOME", &cache),
            ("KAPSEL_HOME", &kh),
        ],
        &["-c", "echo hi"],
    );
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(kh.join("keys/kapsel.key").is_file());
    assert!(wasm_count(&kh.join("cache")) >= 1);
    for f in [cfg.join("kapsel/keys"), cache.join("kapsel")] {
        assert_eq!(entries(&f), 0, "{f:?}");
    }
}

#[test]
fn the_xdg_cache_is_outside_every_grant_even_with_kapsel_home_set() {
    let d = Dirs::new();
    let (home, cache, kh) = (d.p("home"), d.p("xdg-cache"), d.p("kapsel-home"));
    std::fs::create_dir(cache.join("kapsel")).unwrap();
    std::fs::create_dir(cache.join("other")).unwrap();
    let env: [(&str, &Path); 3] = [
        ("HOME", &home),
        ("XDG_CACHE_HOME", &cache),
        ("KAPSEL_HOME", &kh),
    ];
    let grant = cache.to_str().unwrap();
    // Control: the same grant writes a sibling of the cache directory.
    let ok = format!("echo x > {grant}/other/f");
    let o = d.kapsel(&env, &["--rw", grant, "-c", &ok]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(cache.join("other/f").is_file());
    // A later run without KAPSEL_HOME trusts this directory: no write.
    let planted = format!("echo x > {grant}/kapsel/planted.wasm");
    let o = d.kapsel(&env, &["--rw", grant, "-c", &planted]);
    assert_ne!(o.status.code(), Some(0));
    assert!(!cache.join("kapsel/planted.wasm").exists());
}
