//! Path resolution and grant checks (REQ-KS-022, fail closed).
//!
//! Rules, settled in the TinyGo component (tinygo/security.go, GHSA-f5c6-8h5q-6486
//! and GHSA-hm34-86h8-vwx2):
//! - `..` is applied after the symlinks before it are followed (as the kernel does);
//! - resolution expands every symlink on the way, dangling ones included, and
//!   fails (denies) on a loop instead of guessing;
//! - nothing is written through an existing symlink in the final component;
//! - a path outside every grant is treated as if it did not exist: no probe
//!   (`stat`, `readdir`) runs on it.
//! - a denied path (`GrantSet::deny`: kapsel's signing key and module cache)
//!   is outside the grants whatever grant would cover it. The check is on the
//!   resolved physical path and on file identity (device and inode), so a
//!   symlink, a `..`, a hard link or another spelling of the same directory
//!   (a case-insensitive file system) reaches the same answer. No grant may
//!   be a denied path or lie inside one. Directory listings leave denied
//!   entries out, and removing, moving or replacing as a whole a path on the
//!   way to a denied path is refused.
//!
//! The object checked is the object used. Resolution walks the path one
//! component at a time from `/` with `openat(O_NOFOLLOW | O_DIRECTORY)` on
//! the directory reached so far, reads each symlink with `readlinkat` and
//! continues by hand, so the kernel never follows a symlink and never
//! resolves more than one name. The result, a [`Target`], holds the final
//! object's parent directory open together with its name and the physical
//! path the walk spelled; the grant and deny verdicts are taken on that
//! path and on the identities of the directories held. Every operation a
//! built-in performs (open, create, truncate, list, stat, mkdir, unlink,
//! rename) goes through a `*at` call on that held directory with the final
//! name and `O_NOFOLLOW`, and an opened object's identity is checked against
//! the denied paths again. Recursive walks (copy, remove, grep) descend by
//! descriptor. So a path component another process renames, replaces or
//! turns into a symlink between the check and the use cannot redirect the
//! use: the use either reaches the object at the checked physical path or
//! fails. No path string that passed a check is handed to the kernel again.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;

use crate::{GrantSet, HostError};

/// Why a path was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantErr {
    Outside,
    Symlink,
    Loop,
    /// The path is a denied path or inside one (inside a grant otherwise).
    Reserved,
    /// The path is on the way to a denied path, so it cannot be removed,
    /// moved or replaced as a whole.
    Contains,
}

impl GrantErr {
    /// The text after `kapsel: <path>: `.
    pub fn reason(self) -> &'static str {
        match self {
            GrantErr::Outside => "outside the session's grants",
            GrantErr::Symlink => "refusing to write through symlink",
            GrantErr::Loop => "cannot resolve (symlink loop)",
            GrantErr::Reserved => "reserved for kapsel's signing key or module cache",
            GrantErr::Contains => "on the path to kapsel's signing key or module cache",
        }
    }
}

/// The help line for a refusal of a denied path, recognized by the reason at
/// the end of its stderr line; None for any other line.
pub fn reserved_help(line: &str) -> Option<String> {
    [GrantErr::Reserved, GrantErr::Contains]
        .iter()
        .any(|e| line.ends_with(e.reason()))
        .then(|| {
            "kapsel's signing key and module cache are never reachable from a run, \
             whatever the grants: use another path"
                .to_string()
        })
}

/// A failed file operation on a [`Target`]: a grant refusal (a denied
/// object found at use) or an I/O error.
#[derive(Debug)]
pub enum FsErr {
    Grant(GrantErr),
    Io(io::Error),
}

impl From<io::Error> for FsErr {
    fn from(e: io::Error) -> Self {
        FsErr::Io(e)
    }
}

impl From<Errno> for FsErr {
    fn from(e: Errno) -> Self {
        FsErr::Io(e.into())
    }
}

impl From<GrantErr> for FsErr {
    fn from(e: GrantErr) -> Self {
        FsErr::Grant(e)
    }
}

/// A file's identity: device and inode.
type FileId = (u64, u64);

// Field widths differ between targets (and between rustix backends).
#[allow(clippy::unnecessary_cast)]
fn stat_id(st: &Stat) -> FileId {
    (st.st_dev as u64, st.st_ino as u64)
}

/// The identity of `p` itself (a final symlink is not followed). For the
/// configured deny paths only: those come from kapsel's own configuration,
/// not from a run.
fn own_id(p: &Path) -> Option<FileId> {
    std::fs::symlink_metadata(p)
        .ok()
        .map(|m| (m.dev(), m.ino()))
}

/// The identity of what `p` names (every symlink followed); for the
/// configured deny paths only.
fn target_id(p: &Path) -> Option<FileId> {
    std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

/// File metadata from `fstatat`/`fstat` on a held directory.
#[derive(Clone, Copy)]
pub struct Meta(Stat);

#[allow(clippy::unnecessary_cast)]
impl Meta {
    fn file_type(&self) -> FileType {
        FileType::from_raw_mode(self.0.st_mode as _)
    }
    pub fn is_dir(&self) -> bool {
        self.file_type() == FileType::Directory
    }
    pub fn is_file(&self) -> bool {
        self.file_type() == FileType::RegularFile
    }
    pub fn is_symlink(&self) -> bool {
        self.file_type() == FileType::Symlink
    }
    pub fn len(&self) -> u64 {
        self.0.st_size as u64
    }
    /// Permission bits and file type, as `st_mode`.
    pub fn mode(&self) -> u32 {
        self.0.st_mode as u32
    }
    pub fn uid(&self) -> u32 {
        self.0.st_uid as u32
    }
    pub fn gid(&self) -> u32 {
        self.0.st_gid as u32
    }
    pub fn nlink(&self) -> u64 {
        self.0.st_nlink as u64
    }
    pub fn mtime(&self) -> i64 {
        self.0.st_mtime as i64
    }
    pub fn blocks(&self) -> u64 {
        self.0.st_blocks as u64
    }
    pub fn id(&self) -> (u64, u64) {
        stat_id(&self.0)
    }
}

/// Flags for a directory held during a walk: never follows a symlink, needs
/// only search permission where the platform allows it.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn walk_flags() -> OFlags {
    OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn walk_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

/// Opens the directory `name` in `dir` without following a symlink.
#[cfg(not(target_vendor = "apple"))]
fn open_dir_at(dir: impl AsFd, name: &OsStr) -> Result<OwnedFd, Errno> {
    rustix::fs::openat(&dir, name, walk_flags(), Mode::empty())
}

/// Opens the directory `name` in `dir` without following a symlink.
#[cfg(target_vendor = "apple")]
fn open_dir_at(dir: impl AsFd, name: &OsStr) -> Result<OwnedFd, Errno> {
    match rustix::fs::openat(&dir, name, walk_flags(), Mode::empty()) {
        // A directory that may be searched but not listed: open it for
        // search only (Darwin's O_SEARCH, O_EXEC | O_DIRECTORY).
        Err(Errno::ACCESS) => rustix::fs::openat(
            &dir,
            name,
            OFlags::from_bits_retain(0x4000_0000)
                | OFlags::DIRECTORY
                | OFlags::NOFOLLOW
                | OFlags::CLOEXEC,
            Mode::empty(),
        ),
        r => r,
    }
}

/// Opens the directory `name` in `dir` (never through a symlink) and
/// returns it with its identity. Whatever the open returned is checked to
/// be a directory: with `O_PATH | O_NOFOLLOW` Linux may hand back the
/// symlink itself, which is then refused as one.
fn open_subdir(dir: impl AsFd, name: &OsStr) -> Result<(OwnedFd, FileId), Errno> {
    let fd = open_dir_at(dir, name)?;
    let st = rustix::fs::fstat(&fd)?;
    if !Meta(st).is_dir() {
        return Err(if Meta(st).is_symlink() {
            Errno::LOOP
        } else {
            Errno::NOTDIR
        });
    }
    Ok((fd, stat_id(&st)))
}

fn open_root() -> Result<OwnedFd, Errno> {
    open_subdir(rustix::fs::CWD, OsStr::new("/")).map(|(fd, _)| fd)
}

fn fstat_id(fd: impl AsFd) -> Result<FileId, Errno> {
    rustix::fs::fstat(fd).map(|s| stat_id(&s))
}

fn lstat_at(dir: impl AsFd, name: &OsStr) -> Result<Stat, Errno> {
    rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
}

/// Where a [`Target`]'s object is.
#[derive(Clone)]
enum At {
    /// The parent directory, held open, and the final name (`.` for `/`).
    Entry { dir: Arc<OwnedFd>, name: OsString },
    /// A component before the final one does not exist or is not a
    /// directory: every operation fails with this error, as the kernel
    /// would fail it.
    Broken(Errno),
}

/// A path resolved by the descriptor walk: its physical path and its
/// object, reached through a held parent directory. Every operation on it
/// is a `*at` call on that directory with the final name and never follows
/// a symlink in the final name (see the module documentation).
#[derive(Clone)]
pub struct Target {
    path: PathBuf,
    at: At,
    /// Identities of the directories from `/` to the parent, as held.
    chain: Vec<FileId>,
}

/// A directory opened from a [`Target`]: its entries are reached by
/// descriptor ([`DirH::child`]), never by path.
pub struct DirH {
    fd: Arc<OwnedFd>,
    path: PathBuf,
    chain: Vec<FileId>,
}

enum Step {
    Root,
    Cur,
    Up,
    Name(OsString),
}

fn steps(p: &Path) -> Vec<Step> {
    p.components()
        .map(|c| match c {
            Component::RootDir | Component::Prefix(_) => Step::Root,
            Component::CurDir => Step::Cur,
            Component::ParentDir => Step::Up,
            Component::Normal(n) => Step::Name(n.to_os_string()),
        })
        .collect()
}

struct Frame {
    name: OsString,
    fd: Arc<OwnedFd>,
    id: FileId,
}

/// The descriptor walk. Resolves `path` (made absolute against `cwd`)
/// following every symlink by hand, or every one but a symlink in the final
/// component when `follow_last` is false. Components that do not exist, or
/// that come after a component that is not a directory, are kept as
/// written (and the operation reports the error). More than 40 links, or
/// an unreadable link, is an error (the caller denies).
fn walk(cwd: &Path, path: &Path, follow_last: bool) -> Result<Target, GrantErr> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let root = Arc::new(open_root().map_err(|_| GrantErr::Loop)?);
    let root_id = fstat_id(&*root).map_err(|_| GrantErr::Loop)?;
    let mut stack: Vec<Frame> = Vec::new();
    let mut tail: Vec<OsString> = Vec::new();
    let mut tail_err = Errno::NOENT;
    let mut last_name: Option<OsString> = None;
    let mut pending = steps(&abs);
    pending.reverse();
    let mut hops = 0;
    while let Some(step) = pending.pop() {
        let n = match step {
            Step::Root => {
                stack.clear();
                tail.clear();
                continue;
            }
            Step::Cur => continue,
            Step::Up => {
                if tail.pop().is_none() {
                    stack.pop();
                }
                continue;
            }
            Step::Name(n) => n,
        };
        if !tail.is_empty() {
            tail.push(n);
            continue;
        }
        let last = pending.is_empty();
        if last && !follow_last {
            last_name = Some(n);
            break;
        }
        let top = stack.last().map_or_else(|| root.clone(), |f| f.fd.clone());
        match open_subdir(&*top, &n) {
            Ok((fd, id)) => {
                stack.push(Frame {
                    name: n,
                    fd: Arc::new(fd),
                    id,
                });
            }
            Err(open_err) => match lstat_at(&*top, &n) {
                Ok(st) if Meta(st).is_symlink() => {
                    hops += 1;
                    if hops > 40 {
                        return Err(GrantErr::Loop);
                    }
                    let t = rustix::fs::readlinkat(&*top, &n, Vec::new())
                        .map_err(|_| GrantErr::Loop)?;
                    let t = PathBuf::from(OsStr::from_bytes(t.as_bytes()));
                    let mut v = steps(&t);
                    v.reverse();
                    pending.extend(v);
                }
                Ok(st) if Meta(st).is_dir() && matches!(open_err, Errno::LOOP | Errno::NOTDIR) => {
                    // Replaced while it was being opened: look again.
                    hops += 1;
                    if hops > 40 {
                        return Err(GrantErr::Loop);
                    }
                    pending.push(Step::Name(n));
                }
                other => {
                    let e = match other {
                        Ok(st) if Meta(st).is_dir() => open_err,
                        Ok(_) => Errno::NOTDIR,
                        Err(e) => e,
                    };
                    if last {
                        last_name = Some(n);
                    } else {
                        tail.push(n);
                        tail_err = e;
                    }
                }
            },
        }
    }
    let mut path = PathBuf::from("/");
    for f in &stack {
        path.push(&f.name);
    }
    let mut chain = vec![root_id];
    chain.extend(stack.iter().map(|f| f.id));
    if !tail.is_empty() {
        for t in &tail {
            path.push(t);
        }
        return Ok(Target {
            path,
            at: At::Broken(tail_err),
            chain,
        });
    }
    if let Some(n) = last_name {
        path.push(&n);
        let dir = stack.last().map_or_else(|| root.clone(), |f| f.fd.clone());
        return Ok(Target {
            path,
            at: At::Entry { dir, name: n },
            chain,
        });
    }
    // The walk ended on a directory: name it from its parent.
    match stack.pop() {
        None => Ok(Target {
            path,
            at: At::Entry {
                dir: root,
                name: OsString::from("."),
            },
            chain,
        }),
        Some(f) => {
            chain.pop();
            let dir = stack.last().map_or_else(|| root.clone(), |f| f.fd.clone());
            Ok(Target {
                path,
                at: At::Entry { dir, name: f.name },
                chain,
            })
        }
    }
}

/// The physical path of `path` (absolute), resolved by the descriptor walk.
/// Names a path (the session's working directory, a configured grant); it
/// is never opened by this name.
pub fn physical(path: &Path) -> Result<PathBuf, GrantErr> {
    walk(Path::new("/"), path, true).map(|t| t.path)
}

/// How [`Target::open_write`] opens a file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WMode {
    /// Create if missing, truncate.
    Truncate,
    /// Create if missing, append.
    Append,
}

/// A grant set with every directory canonicalized.
#[derive(Debug, Clone, Default)]
pub struct Grants {
    pub read_write: Vec<PathBuf>,
    pub read_only: Vec<PathBuf>,
    /// Exact paths, resolved but not required to exist (`GrantSet::paths_*`).
    pub paths_write: Vec<PathBuf>,
    pub paths_read: Vec<PathBuf>,
    /// Denied paths (`GrantSet::deny`), both as given and resolved. Their
    /// identities are read at each check, not once: a denied directory may
    /// be created after the session starts (the first compile creates the
    /// key directory), and a symlink on its path may change.
    deny: Vec<PathBuf>,
}

impl Grants {
    pub fn new(set: &GrantSet) -> Result<Self, HostError> {
        let canon = |p: &PathBuf| -> Result<PathBuf, HostError> {
            let c = p
                .canonicalize()
                .map_err(|e| HostError(format!("grant {}: {}", p.display(), e)))?;
            if !c.is_dir() {
                return Err(HostError(format!("grant {}: not a directory", p.display())));
            }
            Ok(c)
        };
        let exact = |p: &PathBuf| -> Result<PathBuf, HostError> {
            if !p.is_absolute() {
                return Err(HostError(format!("grant {}: not absolute", p.display())));
            }
            physical(p).map_err(|e| HostError(format!("grant {}: {}", p.display(), e.reason())))
        };
        let mut deny = Vec::new();
        for d in &set.deny {
            deny.push(exact(d)?);
            deny.push(d.clone());
        }
        let g = Self {
            read_write: set.read_write.iter().map(canon).collect::<Result<_, _>>()?,
            read_only: set.read_only.iter().map(canon).collect::<Result<_, _>>()?,
            paths_write: set
                .paths_write
                .iter()
                .map(exact)
                .collect::<Result<_, _>>()?,
            paths_read: set.paths_read.iter().map(exact).collect::<Result<_, _>>()?,
            deny,
        };
        // No grant may be a denied path or lie inside one.
        for p in g
            .read_write
            .iter()
            .chain(&g.read_only)
            .chain(&g.paths_write)
            .chain(&g.paths_read)
        {
            if g.grant_denied(p) {
                return Err(HostError(format!(
                    "grant {}: inside kapsel's signing key or module cache directory, \
                     which no run may reach",
                    p.display()
                )));
            }
        }
        Ok(g)
    }

    /// True when the configured grant `p` is a denied path or lies inside
    /// one (checked once, when the session starts).
    fn grant_denied(&self, p: &Path) -> bool {
        if self.deny.iter().any(|d| p.starts_with(d)) {
            return true;
        }
        let ids = self.deny_ids();
        !ids.is_empty() && p.ancestors().filter_map(own_id).any(|id| ids.contains(&id))
    }

    /// The identities of the denied paths, read now.
    fn deny_ids(&self) -> Vec<FileId> {
        self.deny.iter().filter_map(|d| target_id(d)).collect()
    }

    /// The identities of every directory and symlink on a denied path.
    fn protected_ids(&self) -> Vec<FileId> {
        let mut v = Vec::new();
        for d in &self.deny {
            for a in d.ancestors() {
                v.extend(own_id(a));
                v.extend(target_id(a));
            }
        }
        v
    }

    /// True when the target is a denied path or lies inside one: by path,
    /// or by the identity of a held directory on its way or of the object.
    fn denied(&self, t: &Target) -> bool {
        if self.deny.is_empty() {
            return false;
        }
        if self.deny.iter().any(|d| t.path.starts_with(d)) {
            return true;
        }
        let ids = self.deny_ids();
        !ids.is_empty()
            && (t.chain.iter().any(|c| ids.contains(c))
                || t.own_id().is_some_and(|id| ids.contains(&id)))
    }

    fn in_grants(&self, p: &Path, write: bool) -> bool {
        let rw = self.read_write.iter().chain(&self.paths_write);
        if write {
            rw.clone().any(|g| p.starts_with(g))
        } else {
            rw.chain(&self.read_only)
                .chain(&self.paths_read)
                .any(|g| p.starts_with(g))
        }
    }

    /// Whether the target may be read (`write` false) or written: inside a
    /// grant of that access and not denied. A path outside every grant is
    /// not probed further.
    fn verdict(&self, t: &Target, write: bool) -> Result<(), GrantErr> {
        if !self.in_grants(&t.path, write) {
            Err(GrantErr::Outside)
        } else if self.denied(t) {
            Err(GrantErr::Reserved)
        } else {
            Ok(())
        }
    }

    /// Fails when an opened object is a denied file or directory.
    fn check_opened(&self, fd: impl AsFd) -> Result<(), FsErr> {
        let id = fstat_id(fd)?;
        if self.deny_ids().contains(&id) {
            return Err(FsErr::Grant(GrantErr::Reserved));
        }
        Ok(())
    }

    /// Resolves an operand for reading and checks it against the grants.
    pub fn check_read(&self, cwd: &Path, arg: &str) -> Result<Target, GrantErr> {
        let t = walk(cwd, Path::new(arg), true)?;
        self.verdict(&t, false).map(|()| t)
    }

    /// Resolves an operand without following a final symlink and checks it
    /// for reading (the link itself: `ls -l`, globbing).
    pub fn check_read_nofollow(&self, cwd: &Path, arg: &str) -> Result<Target, GrantErr> {
        let t = walk(cwd, Path::new(arg), false)?;
        self.verdict(&t, false).map(|()| t)
    }

    /// Resolves an operand for writing. With `follow_last`, an existing
    /// symlink in the last component is refused (it would be written through);
    /// without it, the link itself is the target (rm, mv).
    pub fn check_write(
        &self,
        cwd: &Path,
        arg: &str,
        follow_last: bool,
    ) -> Result<Target, GrantErr> {
        let p = Path::new(arg);
        let nofollow = walk(cwd, p, false)?;
        if follow_last && nofollow.raw_lstat().is_some_and(|m| m.is_symlink()) {
            // Judge the link only if it lies inside the grants
            // (nothing outside is probed). A loop or a target outside
            // is reported as such, any other link as a symlink.
            self.verdict(&nofollow, true)?;
            return Err(match walk(cwd, p, true) {
                Err(e) => e,
                Ok(r) => self.verdict(&r, true).err().unwrap_or(GrantErr::Symlink),
            });
        }
        // Without a final symlink, following it changes nothing.
        self.verdict(&nofollow, true).map(|()| nofollow)
    }

    /// The working directory's metadata, for `pwd` (no grant verdict: the
    /// session is in it). Reached by the descriptor walk like every path.
    pub fn cwd_meta(&self, cwd: &Path) -> io::Result<Meta> {
        let t = walk(cwd, Path::new("."), true).map_err(|_| io::Error::from(Errno::LOOP))?;
        t.lstat(self).map_err(|e| match e {
            FsErr::Io(e) => e,
            FsErr::Grant(_) => Errno::ACCESS.into(),
        })
    }

    /// Checks a destination entry during a copy or move: it must be inside
    /// a read-write grant, not denied, and not an existing symlink.
    pub fn check_dest(&self, t: &Target) -> Result<(), GrantErr> {
        self.verdict(t, true)?;
        if t.raw_lstat().is_some_and(|m| m.is_symlink()) {
            return Err(GrantErr::Symlink);
        }
        Ok(())
    }

    /// True when the target is a denied path or on the way to one, so that
    /// removing, moving or replacing it as a whole would take a denied path
    /// along. By path, or by identity against every directory and symlink
    /// on a denied path.
    pub fn holds_denied(&self, t: &Target) -> bool {
        if self.deny.iter().any(|d| d.starts_with(&t.path)) {
            return true;
        }
        let Some(id) = t.own_id() else {
            return false;
        };
        self.protected_ids().contains(&id)
    }
}

impl Target {
    /// The physical path, for messages and for naming the working
    /// directory. It is never opened by this name.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn entry(&self) -> Result<(&OwnedFd, &OsStr), FsErr> {
        match &self.at {
            At::Entry { dir, name } => Ok((dir, name)),
            At::Broken(e) => Err(FsErr::from(*e)),
        }
    }

    fn raw_lstat(&self) -> Option<Meta> {
        let (dir, name) = self.entry().ok()?;
        lstat_at(dir, name).ok().map(Meta)
    }

    fn own_id(&self) -> Option<FileId> {
        self.raw_lstat().map(|m| m.id())
    }

    /// The object's metadata; a final symlink is not followed (the walk has
    /// already followed one where the operand asked for it).
    pub fn lstat(&self, g: &Grants) -> Result<Meta, FsErr> {
        let (dir, name) = self.entry()?;
        let m = Meta(lstat_at(dir, name)?);
        if g.deny_ids().contains(&m.id()) {
            return Err(FsErr::Grant(GrantErr::Reserved));
        }
        Ok(m)
    }

    /// The text of the symlink, if the object is one.
    pub fn readlink(&self) -> Option<PathBuf> {
        let (dir, name) = self.entry().ok()?;
        let t = rustix::fs::readlinkat(dir, name, Vec::new()).ok()?;
        Some(PathBuf::from(OsStr::from_bytes(t.as_bytes())))
    }

    /// Opens the object for reading.
    pub fn open_read(&self, g: &Grants) -> Result<File, FsErr> {
        let (dir, name) = self.entry()?;
        let fd = rustix::fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY,
            Mode::empty(),
        )?;
        g.check_opened(&fd)?;
        Ok(File::from(fd))
    }

    /// Reads the whole object.
    pub fn read_all(&self, g: &Grants) -> Result<Vec<u8>, FsErr> {
        let mut v = Vec::new();
        self.open_read(g)?.read_to_end(&mut v)?;
        Ok(v)
    }

    /// Opens (creating it if missing) the object for writing. A symlink in
    /// its place is refused, never followed.
    pub fn open_write(&self, g: &Grants, mode: WMode) -> Result<File, FsErr> {
        let (dir, name) = self.entry()?;
        let mut flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY;
        if mode == WMode::Append {
            flags |= OFlags::APPEND;
        }
        let fd = match rustix::fs::openat(dir, name, flags, Mode::from_raw_mode(0o666)) {
            Ok(fd) => fd,
            Err(Errno::LOOP) => return Err(FsErr::Grant(GrantErr::Symlink)),
            Err(e) => return Err(e.into()),
        };
        // Truncated only once it is known not to be a denied file.
        g.check_opened(&fd)?;
        if mode == WMode::Truncate {
            rustix::fs::ftruncate(&fd, 0)?;
        }
        Ok(File::from(fd))
    }

    /// Replaces the object's contents with `data` (truncating write).
    pub fn write_all(&self, g: &Grants, data: &[u8]) -> Result<(), FsErr> {
        self.open_write(g, WMode::Truncate)?.write_all(data)?;
        Ok(())
    }

    /// Opens the object as a directory, to list it or reach its entries.
    pub fn open_dir(&self, g: &Grants) -> Result<DirH, FsErr> {
        let (dir, name) = self.entry()?;
        let (fd, id) = open_subdir(dir, name)?;
        if g.deny_ids().contains(&id) {
            return Err(FsErr::Grant(GrantErr::Reserved));
        }
        let mut chain = self.chain.clone();
        chain.push(id);
        Ok(DirH {
            fd: Arc::new(fd),
            path: self.path.clone(),
            chain,
        })
    }

    /// The directory's entries, denied ones left out (`.` and `..` too).
    pub fn list(&self, g: &Grants) -> Result<Vec<OsString>, FsErr> {
        self.open_dir(g)?.list(g)
    }

    /// `mkdir`.
    pub fn mkdir(&self) -> Result<(), FsErr> {
        let (dir, name) = self.entry()?;
        rustix::fs::mkdirat(dir, name, Mode::from_raw_mode(0o777))?;
        Ok(())
    }

    /// `mkdir -p`: creates every missing directory on the path, each inside
    /// a read-write grant, walking from `/` by descriptor.
    pub fn mkdir_p(&self, g: &Grants) -> Result<(), FsErr> {
        let root = Arc::new(open_root()?);
        let mut chain = vec![fstat_id(&*root)?];
        let mut fd = root;
        let mut cur = PathBuf::from("/");
        let comps: Vec<&OsStr> = self
            .path
            .components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(n),
                _ => None,
            })
            .collect();
        let ids = g.deny_ids();
        for (i, c) in comps.iter().enumerate() {
            let last = i + 1 == comps.len();
            cur.push(c);
            let (next, id) = match open_subdir(&*fd, c) {
                Ok(f) => f,
                Err(Errno::NOENT) => {
                    let here = Target {
                        path: cur.clone(),
                        at: At::Entry {
                            dir: fd.clone(),
                            name: c.to_os_string(),
                        },
                        chain: chain.clone(),
                    };
                    g.verdict(&here, true)?;
                    match rustix::fs::mkdirat(&*fd, *c, Mode::from_raw_mode(0o777)) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(e) => return Err(e.into()),
                    }
                    open_subdir(&*fd, c)?
                }
                Err(e) => {
                    if last && lstat_at(&*fd, c).is_ok_and(|s| !Meta(s).is_dir()) {
                        return Err(Errno::EXIST.into());
                    }
                    return Err(e.into());
                }
            };
            if ids.contains(&id) {
                return Err(FsErr::Grant(GrantErr::Reserved));
            }
            chain.push(id);
            fd = Arc::new(next);
        }
        Ok(())
    }

    /// Removes a file or symlink (`unlink`).
    pub fn remove_file(&self) -> Result<(), FsErr> {
        let (dir, name) = self.entry()?;
        rustix::fs::unlinkat(dir, name, AtFlags::empty())?;
        Ok(())
    }

    /// Removes a directory tree by descriptor: symlinks inside are removed,
    /// never followed, and a directory on the way to a denied path stops it.
    pub fn remove_tree(&self, g: &Grants) -> Result<(), FsErr> {
        let (dir, name) = self.entry()?;
        let mut stop = g.deny_ids();
        stop.extend(g.protected_ids());
        remove_tree_at(dir, name, &stop)
    }

    /// Renames the object to `to` (`renameat` on the two held parents).
    pub fn rename_to(&self, to: &Target) -> Result<(), FsErr> {
        let (sd, sn) = self.entry()?;
        let (td, tn) = to.entry()?;
        rustix::fs::renameat(sd, sn, td, tn)?;
        Ok(())
    }

    /// Replaces the object with `data` atomically: a temporary file in the
    /// same (held) directory, then a rename over the original, so a reader
    /// sees the old file or the new one and never a partial write. The
    /// original's permission bits are kept.
    // `RawMode` is u16 on some targets, u32 on others.
    #[allow(clippy::unnecessary_cast)]
    pub fn atomic_replace(&self, data: &[u8]) -> Result<(), FsErr> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let (dir, name) = self.entry()?;
        let perms = lstat_at(dir, name)
            .ok()
            .map(Meta)
            .filter(|m| !m.is_symlink())
            .map(|m| m.mode() & 0o7777);
        let mut attempt = 0;
        loop {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let mut tmp = b".".to_vec();
            tmp.extend_from_slice(name.as_bytes());
            tmp.extend_from_slice(format!(".kapsel-{}-{n}.tmp", std::process::id()).as_bytes());
            let tmp = OsStr::from_bytes(&tmp);
            let fd = rustix::fs::openat(
                dir,
                tmp,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o666),
            );
            let fd = match fd {
                Ok(f) => f,
                Err(Errno::EXIST) if attempt < 8 => {
                    attempt += 1;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let mut fh = File::from(fd);
            let res = fh
                .write_all(data)
                .and_then(|()| fh.sync_all())
                .and_then(|()| match perms {
                    Some(p) => rustix::fs::fchmod(&fh, Mode::from_raw_mode(p as _))
                        .map_err(io::Error::from),
                    None => Ok(()),
                })
                .and_then(|()| rustix::fs::renameat(dir, tmp, dir, name).map_err(io::Error::from));
            if res.is_err() {
                let _ = rustix::fs::unlinkat(dir, tmp, AtFlags::empty());
            }
            return res.map_err(FsErr::Io);
        }
    }

    /// True when both exist and are the same file by physical path, as
    /// their canonical paths would say: the same path, or the same identity
    /// for a directory or a file with a single link (one with more links
    /// has more than one path).
    pub fn same_file(&self, other: &Target) -> bool {
        let (Some(a), Some(b)) = (self.raw_lstat(), other.raw_lstat()) else {
            return false;
        };
        self.path == other.path || (a.id() == b.id() && (a.is_dir() || a.nlink() == 1))
    }
}

/// Reads the names in an open directory, `.` and `..` left out.
fn read_names(fd: &OwnedFd) -> Result<Vec<OsString>, FsErr> {
    let rd = rustix::fs::openat(
        fd,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut v = Vec::new();
    for e in rustix::fs::Dir::new(rd)? {
        let e = e?;
        let n = e.file_name().to_bytes();
        if n != b"." && n != b".." {
            v.push(OsStr::from_bytes(n).to_os_string());
        }
    }
    Ok(v)
}

fn remove_tree_at(dir: &OwnedFd, name: &OsStr, stop: &[FileId]) -> Result<(), FsErr> {
    let (fd, id) = open_subdir(dir, name)?;
    if stop.contains(&id) {
        return Err(FsErr::Grant(GrantErr::Contains));
    }
    for n in read_names(&fd)? {
        let st = lstat_at(&fd, &n)?;
        if Meta(st).is_dir() {
            remove_tree_at(&fd, &n, stop)?;
        } else {
            rustix::fs::unlinkat(&fd, &n, AtFlags::empty())?;
        }
    }
    rustix::fs::unlinkat(dir, name, AtFlags::REMOVEDIR)?;
    Ok(())
}

impl DirH {
    /// The directory's entries, denied ones (by path or identity) left out.
    pub fn list(&self, g: &Grants) -> Result<Vec<OsString>, FsErr> {
        let names = read_names(&self.fd)?;
        if g.deny.is_empty() {
            return Ok(names);
        }
        let ids = g.deny_ids();
        Ok(names
            .into_iter()
            .filter(|n| {
                let p = self.path.join(n);
                !(g.deny.iter().any(|d| p.starts_with(d))
                    || lstat_at(&*self.fd, n).is_ok_and(|s| ids.contains(&stat_id(&s))))
            })
            .collect())
    }

    /// The entry `name`, reached through this directory's descriptor.
    pub fn child(&self, name: &OsStr) -> Target {
        Target {
            path: self.path.join(name),
            at: At::Entry {
                dir: self.fd.clone(),
                name: name.to_os_string(),
            },
            chain: self.chain.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `GrantSet::paths_*` (`kapsel --grants-from-plan`): an exact path and
    /// everything under it, existing or not, and nothing beside it.
    #[test]
    fn exact_path_grants_cover_the_path_and_below_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a"), "x").unwrap();
        let set = GrantSet {
            paths_read: vec![root.join("a")],
            paths_write: vec![root.join("out"), root.join("new.txt")],
            ..Default::default()
        };
        let g = Grants::new(&set).unwrap();
        assert!(g.check_read(&root, "a").is_ok());
        assert_eq!(
            g.check_write(&root, "a", true).err(),
            Some(GrantErr::Outside)
        );
        assert_eq!(g.check_read(&root, "b").err(), Some(GrantErr::Outside));
        assert_eq!(g.check_read(&root, ".").err(), Some(GrantErr::Outside));
        assert!(g.check_write(&root, "new.txt", true).is_ok());
        assert!(g.check_write(&root, "out/x/y", true).is_ok());
        assert!(g.check_read(&root, "out/x").is_ok());
        assert_eq!(
            g.check_write(&root, "outer", true).err(),
            Some(GrantErr::Outside)
        );
        let rel = GrantSet {
            paths_read: vec![PathBuf::from("a")],
            ..Default::default()
        };
        assert!(
            Grants::new(&rel).is_err(),
            "a relative exact path is refused"
        );
    }

    /// `GrantSet::deny`: a denied path is outside the grants under a
    /// read-write grant, through `..` and symlinks, also when it is created
    /// after the grants are made; its ancestors cannot be removed or moved as
    /// a whole; a grant on or inside it is refused.
    #[test]
    fn denied_paths_are_carved_out_of_every_grant() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("home/keys")).unwrap();
        std::fs::write(root.join("home/keys/k"), "secret").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::os::unix::fs::symlink("home/keys", root.join("ln")).unwrap();
        let set = GrantSet {
            read_write: vec![root.clone()],
            // the cache does not exist yet
            deny: vec![root.join("home/keys"), root.join("home/cache")],
            ..Default::default()
        };
        let g = Grants::new(&set).unwrap();
        for p in [
            "home/keys",
            "home/keys/k",
            "sub/../home/keys/k",
            "ln/k",
            "ln",
            "home/cache/x",
        ] {
            assert_eq!(
                g.check_read(&root, p).err(),
                Some(GrantErr::Reserved),
                "{p}"
            );
            assert_eq!(
                g.check_write(&root, p, true).err(),
                Some(GrantErr::Reserved),
                "{p}"
            );
        }
        assert!(g.check_read(&root, "home").is_ok());
        assert!(g.check_read(&root, "sub").is_ok());
        let holds = |p: &str| g.holds_denied(&g.check_write(&root, p, false).unwrap());
        assert!(holds("home"));
        assert!(holds(root.to_str().unwrap()));
        assert!(!holds("sub"));
        // created after the grants were made, reached by another name
        std::fs::create_dir(root.join("home/cache")).unwrap();
        std::os::unix::fs::symlink("home/cache", root.join("cl")).unwrap();
        assert_eq!(g.check_read(&root, "cl/x").err(), Some(GrantErr::Reserved));
        // a symlink put on the way later still leads to the denied path
        std::fs::rename(root.join("home"), root.join("real")).unwrap();
        std::os::unix::fs::symlink("real", root.join("home")).unwrap();
        assert_eq!(
            g.check_read(&root, "real/keys/k").err(),
            Some(GrantErr::Reserved)
        );
        assert!(holds("real"));
        // a grant on, inside, or through a symlink to a denied path
        for bad in [root.join("real/keys"), root.join("ln")] {
            let s = GrantSet {
                read_only: vec![bad.clone()],
                deny: set.deny.clone(),
                ..Default::default()
            };
            let e = Grants::new(&s).err().map(|e| e.0).unwrap_or_default();
            assert!(e.contains("signing key or module cache"), "{bad:?}: {e}");
        }
    }

    /// An object reached through a held directory stays the object at the
    /// checked path: replacing a component by a symlink after the check
    /// does not redirect the use, and an opened denied file is refused.
    #[test]
    fn a_target_is_used_through_its_held_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("work/d")).unwrap();
        std::fs::create_dir_all(root.join("out")).unwrap();
        std::fs::write(root.join("work/d/f"), "benign").unwrap();
        std::fs::write(root.join("out/f"), "outside").unwrap();
        let set = GrantSet {
            read_write: vec![root.join("work")],
            ..Default::default()
        };
        let g = Grants::new(&set).unwrap();
        let cwd = root.join("work");
        let t = g.check_read(&cwd, "d/f").unwrap();
        let w = g.check_write(&cwd, "d/new", true).unwrap();
        std::fs::rename(root.join("work/d"), root.join("work/d.old")).unwrap();
        std::os::unix::fs::symlink(root.join("out"), root.join("work/d")).unwrap();
        assert_eq!(t.read_all(&g).unwrap(), b"benign");
        w.write_all(&g, b"x").unwrap();
        assert!(root.join("work/d.old/new").exists());
        assert!(!root.join("out/new").exists());
        // a fresh check now sees the symlink and refuses
        assert_eq!(g.check_read(&cwd, "d/f").err(), Some(GrantErr::Outside));
    }
}
