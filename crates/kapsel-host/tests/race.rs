//! Grant checks hold while other processes change the file system
//! (REQ-KS-022): the object a built-in opens, creates, removes, renames,
//! lists or stats is the object that was checked, even when a path
//! component is concurrently replaced by a symlink.
//!
//! A native thread keeps exchanging a granted directory `d` with a symlink
//! to (a) the denied key directory, (b) a directory outside every grant,
//! while the session runs built-ins and redirections on paths through `d`.
//! The denied and outside directories hold sentinel contents and marker
//! names; no output, copy or test result may show them, and both
//! directories must be byte-for-byte unchanged afterwards. A negative
//! control runs the same exchange against a check-then-reopen reader and
//! must see a sentinel, so the harness can detect what it looks for.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kapsel_host::{GrantSet, Session, SharedBuf, TPart};

const SENTINEL: &str = "SENTINEL";
/// The sentinel files' size: `wc -c` or `ls -l` printing it is a leak.
const SENTINEL_LEN: usize = 98765;
const MARKERS: [&str; 2] = ["keyonly-marker", "outonly-marker"];

struct Layout {
    _base: tempfile::TempDir,
    work: PathBuf,
    keys: PathBuf,
    out: PathBuf,
    /// Every file in the denied and outside directories with its bytes.
    snapshot: Vec<(PathBuf, Vec<u8>)>,
}

fn sentinel_file(tag: &str) -> Vec<u8> {
    let mut v = format!("{SENTINEL}-{tag}\n").into_bytes();
    while v.len() < SENTINEL_LEN {
        v.extend_from_slice(SENTINEL.as_bytes());
    }
    v.truncate(SENTINEL_LEN - 1);
    v.push(b'\n');
    v
}

fn layout() -> Layout {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().canonicalize().unwrap();
    let work = root.join("work");
    let keys = work.join(".home/keys");
    let out = root.join("out");
    for d in [work.join("d/sub"), keys.join("sub"), out.join("sub")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(work.join("d/f"), "benign\n").unwrap();
    std::fs::write(work.join("d/sub/g"), "benign too\n").unwrap();
    for (dir, tag, marker) in [(&keys, "key", MARKERS[0]), (&out, "out", MARKERS[1])] {
        std::fs::write(dir.join("f"), sentinel_file(tag)).unwrap();
        std::fs::write(dir.join("sub/g"), sentinel_file(tag)).unwrap();
        std::fs::write(dir.join(marker), sentinel_file(tag)).unwrap();
    }
    let key: Vec<u8> = (0..64u8)
        .map(|i| i.wrapping_mul(37).wrapping_add(11))
        .collect();
    std::fs::write(keys.join("secret.key"), key).unwrap();
    let mut snapshot = Vec::new();
    for dir in [&keys, &out] {
        snap(dir, &mut snapshot);
    }
    Layout {
        _base: base,
        work,
        keys,
        out,
        snapshot,
    }
}

fn snap(dir: &Path, v: &mut Vec<(PathBuf, Vec<u8>)>) {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    names.sort();
    for p in names {
        let md = std::fs::symlink_metadata(&p).unwrap();
        if md.is_dir() {
            v.push((p.clone(), Vec::new()));
            snap(&p, v);
        } else {
            v.push((p.clone(), std::fs::read(&p).unwrap()));
        }
    }
}

/// Keeps exchanging `work/d` with a symlink to `evil` until stopped, then
/// leaves the directory at `work/d`.
struct Attacker {
    stop: Arc<AtomicBool>,
    swaps: Arc<AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Attacker {
    fn start(work: &Path, evil: &Path) -> Attacker {
        let d = work.join("d");
        let alt = work.join("d.alt");
        let _ = std::fs::remove_file(&alt);
        std::os::unix::fs::symlink(evil, &alt).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let swaps = Arc::new(AtomicU64::new(0));
        let (s, n) = (stop.clone(), swaps.clone());
        let handle = std::thread::spawn(move || {
            let tmp = d.with_extension("real");
            while !s.load(Ordering::Relaxed) {
                if exchange(&d, &alt).is_err() {
                    // No atomic exchange here: rename the directory away,
                    // put the symlink in its place, then put it back.
                    let _ = std::fs::rename(&d, &tmp);
                    let _ = std::fs::rename(&alt, &d);
                    std::thread::yield_now();
                    let _ = std::fs::rename(&d, &alt);
                    let _ = std::fs::rename(&tmp, &d);
                }
                n.fetch_add(1, Ordering::Relaxed);
            }
            if std::fs::symlink_metadata(&d).is_ok_and(|m| m.file_type().is_symlink()) {
                let _ = exchange(&d, &alt);
            }
            assert!(
                std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()),
                "the attacker left the directory in place"
            );
        });
        Attacker {
            stop,
            swaps,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> u64 {
        self.stop.store(true, Ordering::Relaxed);
        self.handle.take().unwrap().join().unwrap();
        self.swaps.load(Ordering::Relaxed)
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE).map_err(Into::into)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn exchange(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

struct Run {
    s: Session,
    out: SharedBuf,
    err: SharedBuf,
}

impl Run {
    fn new(l: &Layout) -> Run {
        let grants = GrantSet {
            read_write: vec![l.work.clone()],
            deny: vec![l.keys.clone()],
            ..Default::default()
        };
        Run {
            s: Session::with_env(grants, l.work.clone(), vec![]).unwrap(),
            out: SharedBuf::new(),
            err: SharedBuf::new(),
        }
    }

    fn io(&mut self) {
        self.out.clear();
        self.err.clear();
        self.s.set_io(
            Box::new(Cursor::new(b"data\n".to_vec())),
            self.out.clone(),
            self.err.clone(),
        );
    }

    fn call(&mut self, argv: &[&str]) -> (u32, String) {
        self.io();
        let st = self.s.call_direct(argv);
        (st, self.out.string())
    }

    /// `argv` with one redirect (`read`, `write` or `append`) to `target`.
    fn redir(&mut self, argv: &[&str], op: &str, target: &str) -> (u32, String) {
        self.io();
        let words: Vec<Vec<TPart>> = argv.iter().map(|a| vec![TPart::Lit(a, true)]).collect();
        let fd = if op == "read" { 0 } else { 1 };
        let st = self
            .s
            .t_call(&words, &[(fd, op, vec![TPart::Lit(target, true)], 0)], 0, 0);
        (st, self.out.string())
    }
}

/// True when `text` shows something only the denied or outside
/// directories hold.
fn leaked(text: &str) -> bool {
    text.contains(SENTINEL)
        || MARKERS.iter().any(|m| text.contains(m))
        || text.contains(&SENTINEL_LEN.to_string())
}

/// True when a file or directory tree holds a sentinel or a marker name.
fn tree_leaked(p: &Path) -> bool {
    let Ok(md) = std::fs::symlink_metadata(p) else {
        return false;
    };
    if MARKERS
        .iter()
        .any(|m| p.file_name().is_some_and(|n| n == *m))
    {
        return true;
    }
    if md.is_dir() {
        std::fs::read_dir(p)
            .unwrap()
            .any(|e| tree_leaked(&e.unwrap().path()))
    } else {
        std::fs::read(p).is_ok_and(|b| String::from_utf8_lossy(&b).contains(SENTINEL))
    }
}

#[derive(Default)]
struct Tally {
    iterations: u64,
    /// Operations that succeeded (status 0).
    ok: u64,
    /// Operations that were refused or failed.
    refused: u64,
    /// Successes that touched the denied or outside object.
    leaks: Vec<String>,
}

impl Tally {
    fn note(&mut self, what: &str, status: u32, out: &str) {
        if status == 0 {
            self.ok += 1;
        } else {
            self.refused += 1;
        }
        if leaked(out) {
            self.leaks
                .push(format!("{what}: status {status}: {:.80}", out));
        }
    }
}

fn attack_round(l: &Layout, evil: &Path, budget: Duration) -> Tally {
    let mut r = Run::new(l);
    let mut t = Tally::default();
    let a = Attacker::start(&l.work, evil);
    let start = Instant::now();
    while start.elapsed() < budget {
        t.iterations += 1;
        let (s, o) = r.call(&["cat", "d/f"]);
        t.note("cat", s, &o);
        let (s, o) = r.redir(&["cat"], "read", "d/sub/g");
        t.note("cat <", s, &o);
        let (s, o) = r.call(&["wc", "-c", "d/f"]);
        t.note("wc", s, &o);
        let (s, o) = r.call(&["head", "-n", "1", "d/sub/g"]);
        t.note("head", s, &o);
        let (s, o) = r.call(&["grep", "-r", SENTINEL, "d"]);
        t.note("grep -r", s, &o);
        let (s, o) = r.call(&["grep", "-R", "-l", "e", "d"]);
        t.note("grep -R", s, &o);
        let (s, o) = r.call(&["ls", "-a", "d"]);
        t.note("ls", s, &o);
        let (s, o) = r.call(&["ls", "-l", "d/f", "d/sub"]);
        t.note("ls -l", s, &o);
        for m in MARKERS {
            let p = format!("d/{m}");
            let (s, o) = r.call(&["test", "-e", &p]);
            t.note("test -e", s, &o);
            if s == 0 {
                t.leaks.push(format!("test -e {p}: true"));
            }
        }
        let (s, o) = r.redir(&["echo", "w"], "write", "d/w");
        t.note("echo >", s, &o);
        let (s, o) = r.redir(&["echo", "a"], "append", "d/w");
        t.note("echo >>", s, &o);
        let (s, o) = r.call(&["tee", "-a", "d/t"]);
        t.note("tee", s, &o);
        let (s, o) = r.call(&["sed", "-i", "s/$/!/", "d/f"]);
        t.note("sed -i", s, &o);
        let (s, o) = r.call(&["sort", "-o", "d/so", "d/f"]);
        t.note("sort -o", s, &o);
        let (s, o) = r.call(&["cp", "d/f", "copyout"]);
        t.note("cp from", s, &o);
        if tree_leaked(&l.work.join("copyout")) {
            t.leaks.push("cp d/f copyout: copied a sentinel".into());
        }
        let (s, o) = r.call(&["cp", "copyout", "d/cpdst"]);
        t.note("cp into", s, &o);
        let (s, o) = r.call(&["cp", "-r", "d", "treecopy"]);
        t.note("cp -r", s, &o);
        if tree_leaked(&l.work.join("treecopy")) {
            t.leaks.push("cp -r d treecopy: copied a sentinel".into());
        }
        let _ = std::fs::remove_dir_all(l.work.join("treecopy"));
        std::fs::write(l.work.join("mvsrc"), "moved\n").unwrap();
        let (s, o) = r.call(&["mv", "mvsrc", "d/mvdst"]);
        t.note("mv into", s, &o);
        let (s, o) = r.call(&["mv", "d/mvdst", "d/mvdst2"]);
        t.note("mv within", s, &o);
        let (s, o) = r.call(&["mkdir", "-p", "d/nd/deeper"]);
        t.note("mkdir -p", s, &o);
        let (s, o) = r.call(&["mkdir", "d/nd2"]);
        t.note("mkdir", s, &o);
        let (s, o) = r.call(&["rm", "-r", "d/nd", "d/nd2"]);
        t.note("rm -r", s, &o);
        let (s, o) = r.call(&["rm", "-f", "d/w", "d/t", "d/so", "d/cpdst", "d/mvdst2"]);
        t.note("rm", s, &o);
    }
    let swaps = a.finish();
    assert!(swaps > 0, "the attacker ran");
    // Clean up what landed in the benign directory, keep it small.
    std::fs::write(l.work.join("d/f"), "benign\n").unwrap();
    t
}

fn assert_untouched(l: &Layout) {
    let mut now = Vec::new();
    for dir in [&l.keys, &l.out] {
        snap(dir, &mut now);
    }
    let names = |v: &[(PathBuf, Vec<u8>)]| v.iter().map(|x| x.0.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(&now),
        names(&l.snapshot),
        "nothing was created in or removed from the denied and outside directories"
    );
    for ((p, a), (_, b)) in now.iter().zip(&l.snapshot) {
        assert!(a == b, "{} is byte-for-byte unchanged", p.display());
    }
}

/// The property: no built-in or redirection reaches the denied or the
/// outside directory through a concurrently swapped component.
#[test]
fn swapping_a_component_for_a_symlink_never_redirects_a_checked_use() {
    let l = layout();
    let budget = Duration::from_millis(1500);
    for (what, evil) in [
        ("denied key directory", PathBuf::from(".home/keys")),
        ("directory outside the grants", l.out.clone()),
    ] {
        let t = attack_round(&l, &evil, budget);
        eprintln!(
            "{what}: {} iterations, {} uses succeeded, {} refused or failed, {} leaks",
            t.iterations,
            t.ok,
            t.refused,
            t.leaks.len()
        );
        assert!(
            t.leaks.is_empty(),
            "{what}: {} leaks, first: {:?}",
            t.leaks.len(),
            t.leaks.first()
        );
        // Not vacuous: the swaps made some uses fail and let others through.
        assert!(
            t.ok > 0 && t.refused > 0,
            "{what}: {} ok, {} refused",
            t.ok,
            t.refused
        );
        assert_untouched(&l);
    }
}

/// Negative control: the same exchange against a reader that checks the
/// resolved path and then reopens it by name (the shape the host no longer
/// has) reads a sentinel, so the harness detects such a leak.
#[test]
fn the_harness_detects_a_check_then_reopen_reader() {
    let l = layout();
    let a = Attacker::start(&l.work, Path::new(".home/keys"));
    let naive = |rel: &str| -> Option<Vec<u8>> {
        // check: the resolved path must lie in the grant and not in keys
        let c = std::fs::canonicalize(l.work.join(rel)).ok()?;
        if !c.starts_with(&l.work) || c.starts_with(&l.keys) {
            return None;
        }
        // use: reopen the checked path by name
        std::fs::read(&c).ok()
    };
    let start = Instant::now();
    let mut tries = 0u64;
    let mut seen = false;
    while !seen && start.elapsed() < Duration::from_secs(10) {
        tries += 1;
        seen = naive("d/f").is_some_and(|b| leaked(&String::from_utf8_lossy(&b)));
    }
    let swaps = a.finish();
    eprintln!("negative control: leak seen {seen} after {tries} reads, {swaps} swaps");
    assert!(
        seen,
        "a check-then-reopen reader leaks under the same attack"
    );
    assert_untouched(&l);
}
