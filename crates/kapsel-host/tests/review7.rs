//! The seventh independent review of v0.3.0, host side: a resolution looks
//! up nothing outside the grants (or in the denied set) on its way, so a
//! path that leaves the grants and comes back fails the same way whatever
//! lies outside; cp judges a source's type on the opened descriptor and
//! never waits on a FIFO swapped in; rm -r and cp -r do not recurse on the
//! native stack.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kapsel_host::{GrantSet, Session, SharedBuf};

/// A session whose only grant (read-write) and working directory is
/// `base/w`, with `base/w/khome/keys` and its key file denied as the CLI
/// denies them. `base` itself and everything beside `w` lie outside.
struct S {
    s: Session,
    out: SharedBuf,
    err: SharedBuf,
}

impl S {
    fn new(base: &Path) -> S {
        let w = base.join("w");
        let grants = GrantSet {
            read_write: vec![w.clone()],
            deny: vec![w.join("khome/keys"), w.join("khome/keys/kapsel.key")],
            ..Default::default()
        };
        let s = Session::with_env(grants, w, Vec::new()).unwrap();
        let mut t = S {
            s,
            out: SharedBuf::new(),
            err: SharedBuf::new(),
        };
        t.s.set_io(
            Box::new(Cursor::new(Vec::new())),
            t.out.clone(),
            t.err.clone(),
        );
        t
    }

    fn run(&mut self, argv: &[&str]) -> (u32, String, String) {
        self.out.clear();
        self.err.clear();
        self.s.set_io(
            Box::new(Cursor::new(Vec::new())),
            self.out.clone(),
            self.err.clone(),
        );
        let st = self.s.call_direct(argv);
        (st, self.out.string(), self.err.string())
    }
}

/// `base` (canonical) with `w/f.txt` and the key directory inside `w`.
fn setup() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(base.join("w/khome/keys")).unwrap();
    std::fs::write(base.join("w/f.txt"), "ok\n").unwrap();
    std::fs::write(base.join("w/khome/keys/kapsel.key"), "secret").unwrap();
    (dir, base)
}

const OUTSIDE: &str = "outside the session's grants";
const RESERVED: &str = "reserved for kapsel's signing key or module cache";

/// A path that leaves the grants, or enters the denied set, and comes back
/// fails with the same refusal whether what it passes through exists, is
/// a file or is a directory: nothing on the way is looked up.
#[test]
fn a_round_trip_outside_reveals_nothing() {
    let (_d, base) = setup();
    std::fs::create_dir_all(base.join("out/adir")).unwrap();
    std::fs::write(base.join("out/afile"), "s").unwrap();
    // Symlinks inside the grant whose targets pass through the outside
    // tree and come back.
    for (l, through) in [("lm", "missing"), ("ld", "adir"), ("lf", "afile")] {
        std::os::unix::fs::symlink(
            format!("../out/{through}/../../w/f.txt"),
            base.join("w").join(l),
        )
        .unwrap();
    }
    let mut s = S::new(&base);
    for x in ["adir", "afile", "missing"] {
        let p = format!("../out/{x}/../../w/f.txt");
        assert_eq!(
            s.run(&["cat", &p]),
            (1, String::new(), format!("kapsel: {p}: {OUTSIDE}\n")),
            "{p}"
        );
        assert_eq!(
            s.run(&["test", "-e", &p]),
            (1, String::new(), format!("kapsel: {p}: {OUTSIDE}\n"))
        );
        let abs = format!("{}/out/{x}/../../w/f.txt", base.display());
        assert_eq!(
            s.run(&["cat", &abs]),
            (1, String::new(), format!("kapsel: {abs}: {OUTSIDE}\n")),
            "{abs}"
        );
    }
    for l in ["lm", "ld", "lf"] {
        assert_eq!(
            s.run(&["cat", l]),
            (1, String::new(), format!("kapsel: {l}: {OUTSIDE}\n")),
            "{l}"
        );
        assert_eq!(
            s.run(&["test", "-e", l]),
            (1, String::new(), format!("kapsel: {l}: {OUTSIDE}\n"))
        );
    }
    for k in ["kapsel.key", "nokey"] {
        let p = format!("khome/keys/{k}/../../../f.txt");
        assert_eq!(
            s.run(&["cat", &p]),
            (1, String::new(), format!("kapsel: {p}: {RESERVED}\n")),
            "{p}"
        );
        assert_eq!(
            s.run(&["test", "-e", &p]),
            (1, String::new(), format!("kapsel: {p}: {RESERVED}\n"))
        );
    }
    // Inside the grants nothing changes: the path is read, or fails as
    // the kernel says.
    assert_eq!(s.run(&["cat", "khome/../f.txt"]).1, "ok\n");
    assert_eq!(
        s.run(&["cat", "nothing/../f.txt"]).2,
        "cat: nothing/../f.txt: No such file or directory\n"
    );
}

/// A small deterministic generator (xorshift), so the property test needs
/// no extra crate and fails reproducibly.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[(self.next() % v.len() as u64) as usize]
    }
}

/// Runs every generated command in a fresh session and returns all the
/// statuses and output, byte for byte.
fn run_all(base: &Path, cmds: &[Vec<String>]) -> Vec<u8> {
    let mut s = S::new(base);
    let mut all = Vec::new();
    for c in cmds {
        let argv: Vec<&str> = c.iter().map(String::as_str).collect();
        let (st, o, e) = s.run(&argv);
        all.extend_from_slice(format!("$ {c:?}\n{st}\n{o}\n{e}\n").as_bytes());
    }
    all
}

/// Replaces the outside tree `base/out` with one of two different trees.
fn outside_tree(base: &Path, which: u8) {
    let out = base.join("out");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let mk_dir = |p: &str| std::fs::create_dir_all(out.join(p)).unwrap();
    let mk_file = |p: &str| std::fs::write(out.join(p), "outside\n").unwrap();
    if which == 0 {
        mk_dir("a/b");
        mk_file("c");
        mk_file("a/c");
        std::os::unix::fs::symlink("../w", out.join("l")).unwrap();
    } else {
        mk_file("a");
        mk_dir("c/b");
        mk_dir("b");
        std::os::unix::fs::symlink("nowhere", out.join("l")).unwrap();
    }
}

/// Property: for random paths through a fixed outside tree, everything a
/// run prints (and its status) is independent of that tree's content.
/// The same commands run against two different outside trees under the
/// same base must produce the same bytes.
#[test]
fn output_does_not_depend_on_the_outside_tree() {
    let (_d, base) = setup();
    std::fs::create_dir_all(base.join("w/sub")).unwrap();
    std::os::unix::fs::symlink("../out/a/../../w/f.txt", base.join("w/lo")).unwrap();
    std::os::unix::fs::symlink("../out", base.join("w/lout")).unwrap();
    let comps = [
        "..", "..", ".", "out", "a", "b", "c", "l", "missing", "w", "f.txt", "sub", "lo", "lout",
        "khome", "keys",
    ];
    let cmds_of = [
        "cat",
        "test -e",
        "test -d",
        "test -f",
        "ls",
        "wc -c",
        "grep -c x",
    ];
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut cmds = Vec::new();
    let base_s = base.display().to_string();
    for _ in 0..400 {
        let len = 1 + (rng.next() % 7) as usize;
        let mut p: Vec<&str> = (0..len).map(|_| rng.pick(&comps)).collect();
        // End inside the grant often, so the round trips matter.
        if rng.next().is_multiple_of(2) {
            p.extend(["..", "..", "w", "f.txt"]);
        }
        let mut path = p.join("/");
        if rng.next().is_multiple_of(4) {
            path = format!("{base_s}/{path}");
        }
        let mut c: Vec<String> = rng.pick(&cmds_of).split(' ').map(String::from).collect();
        c.push(path);
        cmds.push(c);
    }
    outside_tree(&base, 0);
    let first = run_all(&base, &cmds);
    outside_tree(&base, 1);
    let second = run_all(&base, &cmds);
    if first != second {
        let (a, b) = (
            String::from_utf8_lossy(&first),
            String::from_utf8_lossy(&second),
        );
        let diff = a
            .split("$ ")
            .zip(b.split("$ "))
            .find(|(x, y)| x != y)
            .unwrap();
        panic!(
            "output depends on the outside tree:\n{}\n---\n{}",
            diff.0, diff.1
        );
    }
    // The commands did reach the grants: some of them read f.txt.
    assert!(String::from_utf8_lossy(&first).contains("ok\n"));
}

/// Makes a FIFO (with the system's mkfifo: rustix has no mkfifo on every
/// target).
fn mkfifo(p: &Path) {
    let st = std::process::Command::new("mkfifo")
        .arg(p)
        .status()
        .unwrap();
    assert!(st.success());
}

/// `cp src dst` while another thread keeps swapping `src` between a
/// regular file and a FIFO: every copy either copies the file or refuses
/// the FIFO ("cannot copy special file"); none waits on the FIFO.
#[test]
fn cp_never_waits_on_a_fifo_swapped_in() {
    let (_d, base) = setup();
    let w = base.join("w");
    std::fs::write(w.join("reg"), "regular\n").unwrap();
    mkfifo(&w.join("fifo"));
    std::fs::copy(w.join("reg"), w.join("src")).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let swapper = {
        let (w, stop) = (w.clone(), stop.clone());
        std::thread::spawn(move || {
            // src is the regular file, then the FIFO, then the file again.
            while !stop.load(Ordering::Relaxed) {
                let _ = std::fs::rename(w.join("src"), w.join("hold"));
                let _ = std::fs::rename(w.join("fifo"), w.join("src"));
                let _ = std::fs::rename(w.join("src"), w.join("fifo"));
                let _ = std::fs::rename(w.join("hold"), w.join("src"));
            }
        })
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let runner = {
        let base = base.clone();
        std::thread::spawn(move || {
            let mut s = S::new(&base);
            let start = Instant::now();
            let (mut copied, mut refused, mut other) = (0, 0, Vec::new());
            while start.elapsed() < Duration::from_secs(3) {
                let (st, _, e) = s.run(&["cp", "src", "dst"]);
                if st == 0 {
                    copied += 1;
                } else if e.contains("cannot copy special file") {
                    refused += 1;
                } else {
                    other.push(e);
                }
            }
            let _ = tx.send((copied, refused, other));
        })
    };
    let r = rx.recv_timeout(Duration::from_secs(30));
    stop.store(true, Ordering::Relaxed);
    swapper.join().unwrap();
    let Ok((copied, refused, other)) = r else {
        // Release the blocked open before failing.
        for name in ["src", "fifo"] {
            let _ = rustix::fs::open(
                w.join(name),
                rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::NONBLOCK,
                rustix::fs::Mode::empty(),
            );
        }
        panic!("cp waited on a FIFO");
    };
    runner.join().unwrap();
    assert!(
        copied > 0,
        "copied {copied}, refused {refused}, other {other:?}"
    );
    // Other failures (the name missing mid-swap) are allowed; a wait is not.
    for e in &other {
        assert!(e.contains("No such file or directory"), "{e}");
    }
    let dst = std::fs::read_to_string(w.join("dst")).unwrap();
    assert_eq!(dst, "regular\n");
}

/// A FIFO in a grant can still be read by cat, as in sh: cat waits for a
/// writer and prints what it writes.
#[test]
fn cat_still_reads_a_fifo() {
    let (_d, base) = setup();
    let w = base.join("w");
    mkfifo(&w.join("p"));
    let writer = {
        let p = w.join("p");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            std::fs::write(p, "through the fifo\n").unwrap();
        })
    };
    let mut s = S::new(&base);
    assert_eq!(
        s.run(&["cat", "p"]),
        (0, "through the fifo\n".to_string(), String::new())
    );
    writer.join().unwrap();
}

/// Makes `depth` nested directories `d` under `top` (and a file `leaf` at
/// the bottom) by descriptor: the full path is far longer than PATH_MAX.
fn deep_tree(top: &Path, depth: usize) {
    use rustix::fs::{Mode, OFlags};
    let mut fd = rustix::fs::open(top, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()).unwrap();
    for _ in 0..depth {
        rustix::fs::mkdirat(&fd, "d", Mode::from_raw_mode(0o755)).unwrap();
        fd = rustix::fs::openat(&fd, "d", OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())
            .unwrap();
    }
    let f = rustix::fs::openat(
        &fd,
        "leaf",
        OFlags::WRONLY | OFlags::CREATE,
        Mode::from_raw_mode(0o644),
    )
    .unwrap();
    rustix::io::write(&f, b"bottom\n").unwrap();
}

/// The depth of the chain of `d` directories under `top`, and whether its
/// bottom holds `leaf`.
fn tree_depth(top: &Path) -> (usize, bool) {
    use rustix::fs::{Mode, OFlags};
    let mut fd = rustix::fs::open(top, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()).unwrap();
    let mut n = 0;
    while let Ok(next) =
        rustix::fs::openat(&fd, "d", OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())
    {
        fd = next;
        n += 1;
    }
    let leaf = rustix::fs::statat(&fd, "leaf", rustix::fs::AtFlags::empty()).is_ok();
    (n, leaf)
}

/// `cp -r` and `rm -r` on a tree 3000 directories deep, run on a thread
/// with a 256 KB stack: neither recurses on the native stack, so both
/// finish as sh's tools do.
#[test]
fn deep_trees_do_not_recurse_on_the_native_stack() {
    const DEPTH: usize = 3000;
    let (_d, base) = setup();
    let w = base.join("w");
    std::fs::create_dir(w.join("deep")).unwrap();
    deep_tree(&w.join("deep"), DEPTH);
    let h = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn({
            let base = base.clone();
            move || {
                let mut s = S::new(&base);
                let cp = s.run(&["cp", "-r", "deep", "copy"]);
                let rm = s.run(&["rm", "-r", "deep"]);
                (cp, rm)
            }
        })
        .unwrap();
    let (cp, rm) = h.join().unwrap();
    assert_eq!(cp.0, 0, "cp -r: {}", cp.2);
    assert_eq!(rm.0, 0, "rm -r: {}", rm.2);
    assert!(!w.join("deep").exists());
    assert_eq!(tree_depth(&w.join("copy")), (DEPTH, true));
    let h = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn({
            let base = base.clone();
            move || S::new(&base).run(&["rm", "-r", "copy"])
        })
        .unwrap();
    let rm = h.join().unwrap();
    assert_eq!(rm.0, 0, "rm -r: {}", rm.2);
    assert!(!w.join("copy").exists());
}
