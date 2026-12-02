//! The sixth independent review of v0.3.0, host side: a hard link is the
//! same file for cp and mv; `ls -la` at a grant's top does not probe
//! outside it; `test -L` sees a final symlink; a trailing `/` or a `..`
//! after a non-directory is ENOTDIR; `edit` works on a long name; a
//! resolution that fails with an errno reports that errno.

mod common;

use common::T;
use kapsel_host::ErrorClass;

/// `cp h1 h2` and `mv h1 h2` with h2 a hard link to h1 refuse ("are the
/// same file") and change nothing; inside a tree copy, a destination that
/// is a hard link to its source is refused before it is truncated.
#[test]
fn a_hard_link_is_the_same_file() {
    let mut t = T::new();
    t.write("h1", "data\n");
    std::fs::hard_link(t.path("h1"), t.path("h2")).unwrap();
    t.check(
        &["cp", "h1", "h2"],
        "",
        1,
        "",
        "cp: 'h1' and 'h2' are the same file\n",
    );
    t.check(
        &["mv", "h1", "h2"],
        "",
        1,
        "",
        "mv: 'h1' and 'h2' are the same file\n",
    );
    assert_eq!(t.read("h1"), "data\n");
    assert_eq!(t.read("h2"), "data\n");
    t.write("d/x", "tree\n");
    std::fs::create_dir_all(t.path("e/d")).unwrap();
    std::fs::hard_link(t.path("d/x"), t.path("e/d/x")).unwrap();
    let (s, _, e) = t.run(&["cp", "-r", "d", "e"]);
    assert_eq!(s, 1, "{e}");
    assert!(e.contains("are the same file"), "{e}");
    assert_eq!(t.read("d/x"), "tree\n");
}

/// `ls -la` at the top of a grant shows `..` without its details: its
/// parent lies outside the grants and is not probed. Below the top, `..`
/// is inside and shown in full.
#[test]
fn ls_la_does_not_probe_outside_the_grant() {
    let mut t = T::new();
    std::fs::create_dir(t.path("sub")).unwrap();
    let (s, o, e) = t.run(&["ls", "-la"]);
    assert_eq!(s, 0, "{e}");
    let dotdot = o.lines().find(|l| l.ends_with(" ..")).unwrap();
    assert!(dotdot.starts_with("d????????? "), "{o}");
    assert!(!dotdot.contains(':'), "no date for an unprobed entry: {o}");
    let (s, o, e) = t.run(&["ls", "-la", "sub"]);
    assert_eq!(s, 0, "{e}");
    let dotdot = o.lines().find(|l| l.ends_with(" ..")).unwrap();
    assert!(dotdot.starts_with("drwx"), "{o}");
}

/// `test -L` and `test -h` look at the final symlink itself.
#[test]
fn test_l_sees_a_symlink() {
    let mut t = T::new();
    t.write("f", "x");
    std::os::unix::fs::symlink("f", t.path("l")).unwrap();
    std::os::unix::fs::symlink("missing", t.path("dangling")).unwrap();
    for op in ["-L", "-h"] {
        t.check(&["test", op, "l"], "", 0, "", "");
        t.check(&["test", op, "dangling"], "", 0, "", "");
        t.check(&["test", op, "f"], "", 1, "", "");
        t.check(&["test", op, "nothing"], "", 1, "", "");
    }
    t.check(&["test", "-f", "l"], "", 0, "", "");
}

/// A trailing `/` after a non-directory, or a `..` after one, is ENOTDIR
/// (and after a missing component ENOENT), as the kernel says.
#[test]
fn a_non_directory_cannot_be_traversed() {
    let mut t = T::new();
    t.write("file", "x\n");
    t.check(
        &["cat", "file/../file"],
        "",
        1,
        "",
        "cat: file/../file: Not a directory\n",
    );
    t.check(
        &["cat", "missing/../file"],
        "",
        1,
        "",
        "cat: missing/../file: No such file or directory\n",
    );
    t.check(
        &["cat", "file/"],
        "",
        1,
        "",
        "cat: file/: Not a directory\n",
    );
    let (s, o, e) = t.run(&["ls", "file/"]);
    assert_eq!((s, o.as_str()), (2, ""), "{e}");
    assert!(e.contains("Not a directory"), "{e}");
    t.check(&["ls", "file"], "", 0, "file\n", "");
    std::fs::create_dir(t.path("d")).unwrap();
    t.check(&["ls", "d/"], "", 0, "", "");
    t.check(&["cat", "d/../file"], "", 0, "x\n", "");
}

/// `edit` works on a file whose name is near the length limit (its
/// temporary file has a short name of its own).
#[test]
fn edit_works_on_a_long_name() {
    let mut t = T::new();
    let name = "n".repeat(250);
    t.write(&name, "old\n");
    t.check(&["edit", &name, "-s", "old", "new"], "", 0, "", "");
    assert_eq!(t.read(&name), "new\n");
}

/// A resolution that fails with an errno (here EMFILE: no descriptor left
/// to open `/`) is reported as that error, with its class, not as a
/// symlink loop. Runs in a child process of this test binary, whose
/// descriptors it exhausts.
#[test]
fn a_resolution_error_reports_its_errno() {
    if std::env::var_os("KAPSEL_REVIEW6_CHILD").is_some() {
        return emfile_child();
    }
    let o = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_resolution_error_reports_its_errno",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("KAPSEL_REVIEW6_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
}

fn emfile_child() {
    let mut t = T::new();
    t.write("f", "x\n");
    t.out.clear();
    t.err.clear();
    // Fill every descriptor, then free none: the walk cannot open `/`.
    let mut l = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    l.current = Some(128);
    rustix::process::setrlimit(rustix::process::Resource::Nofile, l).unwrap();
    let mut held = Vec::new();
    let anchor = std::fs::File::open("/").unwrap();
    while let Ok(fd) = rustix::io::dup(&anchor) {
        held.push(fd);
    }
    let st = t.s.call_direct(&["cat", "f"]);
    let err = t.err.string();
    let errors = t.s.run_errors().to_vec();
    drop(held);
    assert_eq!(st, 1, "{err}");
    assert_eq!(err, "cat: f: Too many open files\n");
    assert_eq!(errors.last().map(|e| e.class), Some(ErrorClass::Io));
}
