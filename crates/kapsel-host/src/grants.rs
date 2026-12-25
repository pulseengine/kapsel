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
//! - nothing outside the grants is looked up on the way either: before a
//!   name is opened, stat'ed or read as a link (an intermediate component,
//!   a component of a followed symlink's target, a `..` climbed), its
//!   physical path must be inside a grant or on the way to a grant root
//!   from `/`, and not a denied path; otherwise the whole resolution fails
//!   as outside (or reserved). A path that leaves the grants and comes back
//!   is refused, whatever lies outside.
//! - a denied path (`GrantSet::deny`: kapsel's signing key and module cache)
//!   is outside the grants whatever grant would cover it. The check is on the
//!   resolved physical path and on file identity (device and inode), so a
//!   symlink, a `..`, a hard link or another spelling of the same directory
//!   (a case-insensitive file system) reaches the same answer. The path
//!   comparison is made on case-folded names, so a name that does not
//!   exist yet (no identity to compare) is refused under every spelling a
//!   case-insensitive file system treats as the same; on a case-sensitive
//!   one, a distinct name differing from a denied one only in case is
//!   refused too. No grant may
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
//! descriptor. A walk holds the directory it has reached (and its parent
//! while known), not one descriptor per component: going back up opens
//! `..` of the held directory and accepts it only if its identity is the
//! one recorded on the way down, and fails closed otherwise; so depth is
//! bounded by path length, not by the descriptor limit. So a path component another process renames, replaces or
//! turns into a symlink between the check and the use cannot redirect the
//! use: the use either reaches the object at the checked physical path or
//! fails. No path string that passed a check is handed to the kernel again.

use std::borrow::Cow;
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

use crate::runerr::ErrorClass;
use crate::{GrantSet, GrantSource, HostError};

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
    /// A directory reached again through `..` is not the one recorded on
    /// the way down (it was moved meanwhile): resolution fails closed.
    Moved,
    /// The path is under a `deny_read` path of ZWINGER_GRANTS (and not
    /// inside a read grant made inside it).
    DenyRead,
    /// The path is under a `deny_write` path of ZWINGER_GRANTS.
    DenyWrite,
    /// The path is on the way to a `deny_read` or `deny_write` path, so it
    /// cannot be removed, moved or replaced as a whole.
    HoldsDenied,
    /// The directory is the working directory or a grant root, or holds
    /// one, so it cannot be removed as a whole.
    HoldsRoot,
    /// The resolution itself failed with an operating system error.
    Io(Errno),
}

impl GrantErr {
    /// The text after `kapsel: <path>: `.
    pub fn reason(self) -> Cow<'static, str> {
        match self {
            GrantErr::Outside => "outside the session's grants".into(),
            GrantErr::Symlink => "refusing to write through symlink".into(),
            GrantErr::Loop => "cannot resolve (symlink loop)".into(),
            GrantErr::Reserved => "reserved for kapsel's signing key or module cache".into(),
            GrantErr::Contains => "on the path to kapsel's signing key or module cache".into(),
            GrantErr::Moved => "a directory on the path moved while it was resolved".into(),
            GrantErr::DenyRead => "denied by ZWINGER_GRANTS (deny_read)".into(),
            GrantErr::DenyWrite => "denied by ZWINGER_GRANTS (deny_write)".into(),
            GrantErr::HoldsDenied => "holds a path ZWINGER_GRANTS denies".into(),
            GrantErr::HoldsRoot => {
                "is or holds the working directory or a grant root; refusing to remove it".into()
            }
            GrantErr::Io(e) => crate::shell::errstr(&io::Error::from(e)).into(),
        }
    }

    /// The class a refusal is recorded under.
    pub fn class(self) -> ErrorClass {
        match self {
            GrantErr::Outside
            | GrantErr::Reserved
            | GrantErr::Contains
            | GrantErr::DenyRead
            | GrantErr::DenyWrite
            | GrantErr::HoldsDenied
            | GrantErr::HoldsRoot => ErrorClass::Grants,
            GrantErr::Symlink | GrantErr::Loop => ErrorClass::Symlink,
            GrantErr::Moved => ErrorClass::Io,
            GrantErr::Io(e) => ErrorClass::of_io(&io::Error::from(e)),
        }
    }
}

/// The help line for a refusal of a denied path, recognized by the reason at
/// the end of its stderr line; None for any other line.
pub fn reserved_help(line: &str) -> Option<String> {
    if [
        GrantErr::DenyRead,
        GrantErr::DenyWrite,
        GrantErr::HoldsDenied,
    ]
    .iter()
    .any(|e| line.ends_with(&*e.reason()))
    {
        return Some(
            "the zwinger profile denies this path (deny_read or deny_write); kapsel cannot \
             lift that: use another path, or change the profile"
                .to_string(),
        );
    }
    if line.ends_with(&*GrantErr::HoldsRoot.reason()) {
        return Some(
            "kapsel never removes the working directory, a grant root or a directory that \
             holds one: remove the subdirectories you mean by name"
                .to_string(),
        );
    }
    [GrantErr::Reserved, GrantErr::Contains]
        .iter()
        .any(|e| line.ends_with(&*e.reason()))
        .then(|| {
            "kapsel's signing key and module cache are never reachable from a run, \
             whatever the grants: use another path"
                .to_string()
        })
}

/// The help line for a grants refusal under ZWINGER_GRANTS: the zwinger
/// profile decides the grants, so it does not suggest `--rw` / `--ro`
/// (refused there). None for another class or a standalone session, whose
/// help comes from [`crate::help_for`].
pub fn zwinger_help(
    source: GrantSource,
    class: ErrorClass,
    operand: Option<&str>,
) -> Option<String> {
    (source == GrantSource::Zwinger && class == ErrorClass::Grants).then(|| {
        format!(
            "{} is outside ZWINGER_GRANTS: the zwinger profile decides the grants, so change \
             the profile to reach it",
            operand.map_or_else(|| "the path".to_string(), |o| format!("`{o}`"))
        )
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

/// The identities of each path and of every directory on the way to it
/// (itself and as followed); for the grant roots and the working directory,
/// which come from kapsel's configuration and the session, not from a run.
fn ids_on_the_way<'a>(paths: impl Iterator<Item = &'a Path>) -> Vec<FileId> {
    let mut v = Vec::new();
    for p in paths {
        for a in p.ancestors() {
            v.extend(own_id(a));
            v.extend(target_id(a));
        }
    }
    v.sort_unstable();
    v.dedup();
    v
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
    /// The type letter `ls -l` shows.
    pub fn type_char(&self) -> char {
        match self.file_type() {
            FileType::Symlink => 'l',
            FileType::Directory => 'd',
            FileType::Fifo => 'p',
            FileType::Socket => 's',
            FileType::CharacterDevice => 'c',
            FileType::BlockDevice => 'b',
            _ => '-',
        }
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

/// A directory on the walk's stack: its name and identity. Only the
/// directory reached last is held open (and its parent while known), so a
/// walk holds a fixed number of descriptors whatever the depth; `..` reopens
/// the parent through the held directory and checks it is the one recorded.
struct Frame {
    name: OsString,
    id: FileId,
}

/// Opens `..` of the held directory `fd` and checks that it is the directory
/// `want` recorded on the way down; anything else fails closed.
fn open_parent(fd: &OwnedFd, want: FileId) -> Result<OwnedFd, GrantErr> {
    let (p, id) = open_subdir(fd, OsStr::new("..")).map_err(GrantErr::Io)?;
    if id != want {
        return Err(GrantErr::Moved);
    }
    Ok(p)
}

/// True when the operand's spelling requires a directory: a trailing `/`
/// (or `/.`), which `Path::components` drops.
fn needs_dir(p: &Path) -> bool {
    let b = p.as_os_str().as_bytes();
    b.len() > 1 && (b.ends_with(b"/") || b.ends_with(b"/."))
}

/// The descriptor walk. Resolves `path` (made absolute against `cwd`)
/// following every symlink by hand, or every one but a symlink in the final
/// component when `follow_last` is false. Components that do not exist, or
/// that come after a component that is not a directory, are kept as
/// written and the target fails every operation with the error the kernel
/// gives (`ENOENT`, `ENOTDIR`), a later `..` included. More than 40 links
/// is a loop; any other failure is reported with its errno.
///
/// With a [`Gate`], every name is judged before it is looked up (opened,
/// stat'ed or read as a link), and a `..` before it is climbed: its
/// physical path must be inside a grant or on the way to one, and not a
/// denied path; otherwise the whole resolution fails (outside, or
/// reserved) without touching it. So nothing outside the grants, and
/// nothing denied, decides how a path resolves: a path that leaves the
/// grants and comes back fails the same way whatever lies outside. Without
/// a gate (kapsel's own configuration: the grants, the working directory)
/// nothing is judged.
fn walk(
    gate: Option<&Gate>,
    cwd: &Path,
    path: &Path,
    follow_last: bool,
) -> Result<Target, GrantErr> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    walk_from(gate, None, &abs, follow_last)
}

/// The descriptor walk from a held directory (`start`, for a relative
/// `path`) or from `/`.
fn walk_from(
    gate: Option<&Gate>,
    start: Option<&DirH>,
    path: &Path,
    follow_last: bool,
) -> Result<Target, GrantErr> {
    let root = Arc::new(open_root().map_err(GrantErr::Io)?);
    let root_id = fstat_id(&*root).map_err(GrantErr::Io)?;
    let mut stack: Vec<Frame> = Vec::new();
    // The directory at the top of the stack (`/` when it is empty), the
    // one below it while it is known without reopening, and the physical
    // path of the top (what the gate judges a name against).
    let mut cur = root.clone();
    let mut parent: Option<Arc<OwnedFd>> = None;
    let mut here = PathBuf::from("/");
    // Judges the physical path of a name before it is looked up.
    let judge = |q: &Path| gate.map_or(Ok(()), |g| g.may_look_up(q));
    // Judges an object a lookup the gate allowed found: a denied identity
    // (another spelling of a denied path) stops the walk at once.
    let judge_id = |q: &Path, id: FileId| gate.map_or(Ok(()), |g| g.may_use(q, id));
    if let Some(d) = start {
        here = d.path.clone();
        let names: Vec<&OsStr> = normal_names(&d.path);
        if d.chain.first() != Some(&root_id) || names.len() + 1 != d.chain.len() {
            return Err(GrantErr::Moved);
        }
        for (n, id) in names.iter().zip(&d.chain[1..]) {
            stack.push(Frame {
                name: n.to_os_string(),
                id: *id,
            });
        }
        cur = d.fd.clone();
    }
    let must_dir = needs_dir(path);
    let mut tail: Vec<OsString> = Vec::new();
    // Set once a component is missing or not a directory: everything
    // after it is kept as written (nothing more is looked up), and the
    // target is broken.
    let mut broken: Option<Errno> = None;
    let mut last_name: Option<OsString> = None;
    let mut pending = steps(path);
    pending.reverse();
    let mut hops = 0;
    let mut retries = 0;
    while let Some(step) = pending.pop() {
        let n = match step {
            Step::Root => {
                stack.clear();
                tail.clear();
                cur = root.clone();
                parent = None;
                here = PathBuf::from("/");
                continue;
            }
            Step::Cur => continue,
            Step::Up => {
                if tail.pop().is_some() {
                    continue;
                }
                if stack.is_empty() {
                    // `/..` is `/`.
                    continue;
                }
                if broken.is_some() {
                    // Past a broken component only the spelling is kept.
                    stack.pop();
                    here.pop();
                    continue;
                }
                let mut up = here.clone();
                up.pop();
                judge(&up)?;
                stack.pop();
                cur = match parent.take() {
                    Some(p) => p,
                    None => match stack.last() {
                        None => root.clone(),
                        Some(f) => Arc::new(open_parent(&cur, f.id)?),
                    },
                };
                here = up;
                continue;
            }
            Step::Name(n) => n,
        };
        if broken.is_some() {
            tail.push(n);
            continue;
        }
        judge(&here.join(&n))?;
        let last = pending.is_empty();
        if last && !follow_last {
            last_name = Some(n);
            break;
        }
        match open_subdir(&*cur, &n) {
            Ok((fd, id)) => {
                judge_id(&here.join(&n), id)?;
                parent = Some(std::mem::replace(&mut cur, Arc::new(fd)));
                here.push(&n);
                stack.push(Frame { name: n, id });
            }
            Err(open_err) => match lstat_at(&*cur, &n) {
                Ok(st) if Meta(st).is_symlink() => {
                    hops += 1;
                    if hops > 40 {
                        return Err(GrantErr::Loop);
                    }
                    match rustix::fs::readlinkat(&*cur, &n, Vec::new()) {
                        Ok(t) => {
                            let t = PathBuf::from(OsStr::from_bytes(t.as_bytes()));
                            let mut v = steps(&t);
                            v.reverse();
                            pending.extend(v);
                        }
                        // Replaced or removed between the lstat and the
                        // readlink: look again.
                        Err(e @ (Errno::INVAL | Errno::NOENT)) => {
                            hops -= 1;
                            retries += 1;
                            if retries > 40 {
                                return Err(GrantErr::Io(e));
                            }
                            pending.push(Step::Name(n));
                        }
                        Err(e) => return Err(GrantErr::Io(e)),
                    }
                }
                Ok(st) if Meta(st).is_dir() && matches!(open_err, Errno::LOOP | Errno::NOTDIR) => {
                    // Replaced while it was being opened: look again.
                    retries += 1;
                    if retries > 40 {
                        return Err(GrantErr::Io(open_err));
                    }
                    pending.push(Step::Name(n));
                }
                other => {
                    let e = match other {
                        Ok(st) => {
                            judge_id(&here.join(&n), stat_id(&st))?;
                            if Meta(st).is_dir() {
                                open_err
                            } else {
                                Errno::NOTDIR
                            }
                        }
                        Err(e) => e,
                    };
                    if last {
                        last_name = Some(n);
                    } else {
                        tail.push(n);
                        broken = Some(e);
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
    if let Some(e) = broken {
        for t in &tail {
            path.push(t);
        }
        return Ok(Target {
            path,
            at: At::Broken(e),
            chain,
        });
    }
    if let Some(n) = last_name {
        path.push(&n);
        // `file/`: a trailing slash after something that is not a
        // directory (a symlink kept as itself aside) is ENOTDIR.
        if must_dir
            && lstat_at(&*cur, &n)
                .is_ok_and(|st| !Meta(st).is_dir() && !(Meta(st).is_symlink() && !follow_last))
        {
            return Ok(Target {
                path,
                at: At::Broken(Errno::NOTDIR),
                chain,
            });
        }
        return Ok(Target {
            path,
            at: At::Entry { dir: cur, name: n },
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
            let dir = match parent {
                Some(p) => p,
                None => match stack.last() {
                    None => root,
                    Some(pf) => Arc::new(open_parent(&cur, pf.id)?),
                },
            };
            Ok(Target {
                path,
                at: At::Entry { dir, name: f.name },
                chain,
            })
        }
    }
}

/// What a walk under the grants may look up (see [`walk`]): read once per
/// resolution, the identities of the denied paths included.
struct Gate<'a> {
    g: &'a Grants,
    deny_ids: Vec<FileId>,
    /// The identities of the deny_read paths ([`Grants::zw_read_ids`]).
    zw_read_ids: Vec<FileId>,
}

impl Gate<'_> {
    /// Whether the name with physical path `q` may be looked up: `q` must
    /// be inside a grant (any access) or on the way to one, and not a
    /// denied path under any case spelling ([`Grants::under_deny`]). Judged
    /// on the path alone, before anything is touched.
    fn may_look_up(&self, q: &Path) -> Result<(), GrantErr> {
        if !(self.g.in_grants(q, false) || self.g.on_the_way(q)) {
            Err(GrantErr::Outside)
        } else if self.g.under_deny(q) {
            Err(GrantErr::Reserved)
        } else if self.g.read_denied(q) && !self.g.on_the_way(q) {
            // Nothing under a deny_read path is looked up, except on the
            // way to a read grant made inside it.
            Err(GrantErr::DenyRead)
        } else {
            Ok(())
        }
    }

    /// Whether an object found by an allowed lookup, at physical path `q`,
    /// may be used further: not a denied identity. A deny_read directory is
    /// passed through only on the way to a read grant made inside it.
    fn may_use(&self, q: &Path, id: FileId) -> Result<(), GrantErr> {
        if self.deny_ids.contains(&id) {
            Err(GrantErr::Reserved)
        } else if self.zw_read_ids.contains(&id) && !self.g.on_the_way(q) {
            Err(GrantErr::DenyRead)
        } else {
            Ok(())
        }
    }
}

/// A path folded for comparison with the denied paths: one string per
/// component (`..` kept as itself, `/` and `.` dropped), each name
/// folded by [`fold_name`]. Two names a case-insensitive file system
/// treats as the same fold to the same string; a name that is not valid
/// UTF-8 folds lossily, which can only make more names compare equal.
fn fold(p: &Path) -> Vec<String> {
    p.components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(fold_name(n)),
            Component::ParentDir => Some("..".to_string()),
            _ => None,
        })
        .collect()
}

/// One name folded: decomposed (Unicode normalization form D), put in lower,
/// upper and lower case again, and decomposed. Lower case alone keeps letters
/// apart that APFS treats as one, such as the micro sign and the Greek mu.
/// Measured on APFS (macOS 27.3) over every character with a case mapping:
/// names it treats as equal fold to one string. Some names it keeps apart do
/// too (a dotless i and an i). A denied path that exists is also refused by
/// identity.
fn fold_name(n: &OsStr) -> String {
    use unicode_normalization::UnicodeNormalization;
    // Character by character: `str::to_lowercase` treats a final sigma apart.
    let lower = |s: String| -> String { s.chars().flat_map(char::to_lowercase).collect() };
    let s = lower(n.to_string_lossy().nfd().collect());
    lower(s.to_uppercase().nfd().collect()).nfd().collect()
}

/// The normal components of a physical path.
fn normal_names(p: &Path) -> Vec<&OsStr> {
    p.components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n),
            _ => None,
        })
        .collect()
}

/// The physical path of `path` (absolute), resolved by the descriptor walk.
/// Names a path (the session's working directory, a configured grant); it
/// is never opened by this name.
pub fn physical(path: &Path) -> Result<PathBuf, GrantErr> {
    walk(None, Path::new("/"), path, true).map(|t| t.path)
}

/// How [`Target::open_write`] opens a file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WMode {
    /// Create if missing, truncate.
    Truncate,
    /// Create if missing, append.
    Append,
    /// Create if missing, contents kept (the caller truncates once it has
    /// compared the opened file with its source).
    Keep,
}

/// A grant set with every directory canonicalized.
#[derive(Debug, Clone, Default)]
pub struct Grants {
    /// Where the grants come from (`GrantSet::source`).
    pub source: GrantSource,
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
    /// `deny` case-folded component by component ([`fold`]): every path
    /// comparison against a denied path is made on these.
    deny_folded: Vec<Vec<String>>,
    /// The identities the denied paths had when the session started, kept
    /// in addition to the ones read at each check: renaming a directory on
    /// a denied path during the session does not lift the denial of what
    /// was there.
    start_ids: Vec<FileId>,
    /// The same for every directory and symlink on a denied path.
    start_protected: Vec<FileId>,
    /// Every grant root: resolved, and as configured when that spelling is
    /// absolute (`/tmp/w` for `/private/tmp/w`). A name on the way to one
    /// of them (an ancestor or the root itself) may be looked up although
    /// it lies outside the grants: absolute paths and symlinks reach the
    /// grants through it.
    roots: Vec<PathBuf>,
    /// `GrantSet::deny_read` and `deny_write`, as given and resolved,
    /// case-folded like `deny_folded`. Compared by path and, for the paths
    /// that exist, by file identity like `deny`; the kernel sandbox zwinger
    /// sets up enforces them, this is a usability pre-check.
    deny_read_folded: Vec<Vec<String>>,
    deny_write_folded: Vec<Vec<String>>,
    /// The same paths, as given and resolved, for their identities.
    zw_read_paths: Vec<PathBuf>,
    zw_write_paths: Vec<PathBuf>,
    /// The identities those paths, and every directory and symlink on the
    /// way to them, had when the session started (as `start_ids` and
    /// `start_protected`).
    zw_start_read_ids: Vec<FileId>,
    zw_start_write_ids: Vec<FileId>,
    zw_start_protected: Vec<FileId>,
    /// The read-only grant roots (resolved and as given), case-folded: a
    /// read grant inside a deny_read path is a stated exception.
    read_roots_folded: Vec<Vec<String>>,
    /// The identities every grant root, and every directory on the way to
    /// one, had when the session started; kept so a root moved during the
    /// session is still never removed (as `start_ids` for denied paths).
    start_root_ids: Vec<FileId>,
    /// The same for the working directory the session started in (the
    /// first [`Grants::set_cwd`]), and for the current one.
    start_cwd_ids: Vec<FileId>,
    cwd_ids: Vec<FileId>,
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
        let both = |v: &[PathBuf]| -> Result<Vec<PathBuf>, HostError> {
            let mut out = Vec::new();
            for d in v {
                out.push(exact(d)?);
                out.push(d.clone());
            }
            Ok(out)
        };
        let zw_read_paths = both(&set.deny_read)?;
        let zw_write_paths = both(&set.deny_write)?;
        let deny_read_folded = zw_read_paths.iter().map(|d| fold(d)).collect();
        let deny_write_folded = zw_write_paths.iter().map(|d| fold(d)).collect();
        let mut g = Self {
            read_write: set.read_write.iter().map(canon).collect::<Result<_, _>>()?,
            read_only: set.read_only.iter().map(canon).collect::<Result<_, _>>()?,
            paths_write: set
                .paths_write
                .iter()
                .map(exact)
                .collect::<Result<_, _>>()?,
            paths_read: set.paths_read.iter().map(exact).collect::<Result<_, _>>()?,
            deny_folded: deny.iter().map(|d| fold(d)).collect(),
            deny,
            start_ids: Vec::new(),
            start_protected: Vec::new(),
            roots: Vec::new(),
            deny_read_folded,
            deny_write_folded,
            read_roots_folded: Vec::new(),
            start_root_ids: Vec::new(),
            start_cwd_ids: Vec::new(),
            cwd_ids: Vec::new(),
            source: set.source,
            zw_read_paths,
            zw_write_paths,
            zw_start_read_ids: Vec::new(),
            zw_start_write_ids: Vec::new(),
            zw_start_protected: Vec::new(),
        };
        g.start_ids = g.deny_ids();
        g.start_protected = g.protected_ids();
        g.zw_start_read_ids = g.zw_read_ids();
        g.zw_start_write_ids = g.zw_write_ids();
        g.zw_start_protected = g.zw_protected_ids();
        let given = set
            .read_write
            .iter()
            .chain(&set.read_only)
            .chain(&set.paths_write)
            .chain(&set.paths_read)
            // A spelling with `..` or `.` names no fixed path to walk.
            .filter(|p| {
                p.is_absolute()
                    && p.components()
                        .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
            })
            .cloned()
            .collect::<Vec<_>>();
        g.roots = g
            .read_write
            .iter()
            .chain(&g.read_only)
            .chain(&g.paths_write)
            .chain(&g.paths_read)
            .cloned()
            .chain(given)
            .collect();
        g.read_roots_folded = g
            .read_only
            .iter()
            .chain(&g.paths_read)
            .chain(set.read_only.iter().chain(&set.paths_read))
            .map(|p| fold(p))
            .collect();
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
        g.start_root_ids = g.root_ids_now();
        Ok(g)
    }

    /// The identities of every grant root and every directory on the way to
    /// one, read now.
    fn root_ids_now(&self) -> Vec<FileId> {
        ids_on_the_way(
            self.roots
                .iter()
                .chain(&self.read_write)
                .chain(&self.read_only)
                .map(PathBuf::as_path),
        )
    }

    /// Records the working directory's identity and those of the
    /// directories on the way to it; the first call also records the
    /// session's starting directory, kept for the whole session.
    pub fn set_cwd(&mut self, cwd: &Path) {
        self.cwd_ids = ids_on_the_way(std::iter::once(cwd));
        if self.start_cwd_ids.is_empty() {
            self.start_cwd_ids = self.cwd_ids.clone();
        }
    }

    /// Every identity a directory removal must stop at: the grant roots and
    /// the starting and current working directories, with the directories
    /// on the way to them, as recorded and as read now.
    fn root_stop_ids(&self, cwd: &Path) -> Vec<FileId> {
        let mut v = self.start_root_ids.clone();
        v.extend(&self.start_cwd_ids);
        v.extend(&self.cwd_ids);
        v.extend(self.root_ids_now());
        v.extend(ids_on_the_way(std::iter::once(cwd)));
        v
    }

    /// True when the physical path `p` may not be read under `deny_read`:
    /// it lies under a deny_read path, and not inside a read grant made
    /// strictly inside that path (zwinger's stated exception: one public key
    /// in a secrets directory). Compared on case-folded names like
    /// [`Grants::under_deny`], so it over-refuses on a case-sensitive file
    /// system rather than under-refuse on a case-insensitive one.
    fn read_denied(&self, p: &Path) -> bool {
        if self.deny_read_folded.is_empty() {
            return false;
        }
        let p = fold(p);
        self.deny_read_folded.iter().any(|d| {
            p.starts_with(d)
                && !self
                    .read_roots_folded
                    .iter()
                    .any(|r| r.len() > d.len() && r.starts_with(d) && p.starts_with(r))
        })
    }

    /// True when the physical path `p` lies inside a read grant made
    /// strictly inside a deny_read path (the stated exception, for reads).
    fn read_exception(&self, p: &Path) -> bool {
        let p = fold(p);
        self.read_roots_folded.iter().any(|r| {
            p.starts_with(r)
                && self
                    .deny_read_folded
                    .iter()
                    .any(|d| r.len() > d.len() && r.starts_with(d))
        })
    }

    /// The identities of `paths` now (symlinks followed), with `start`.
    fn ids_of(paths: &[PathBuf], start: &[FileId]) -> Vec<FileId> {
        let mut v = start.to_vec();
        for id in paths.iter().filter_map(|d| target_id(d)) {
            if !v.contains(&id) {
                v.push(id);
            }
        }
        v
    }

    /// The identities of the deny_read paths that exist, now and at start.
    fn zw_read_ids(&self) -> Vec<FileId> {
        Self::ids_of(&self.zw_read_paths, &self.zw_start_read_ids)
    }

    /// The identities of the deny_write paths that exist, now and at start.
    fn zw_write_ids(&self) -> Vec<FileId> {
        Self::ids_of(&self.zw_write_paths, &self.zw_start_write_ids)
    }

    /// The identities of every deny_read and deny_write path and of each
    /// directory and symlink on the way to one, now and at start.
    fn zw_protected_ids(&self) -> Vec<FileId> {
        let mut v = self.zw_start_protected.clone();
        for d in self.zw_read_paths.iter().chain(&self.zw_write_paths) {
            for a in d.ancestors() {
                v.extend(own_id(a));
                v.extend(target_id(a));
            }
        }
        v
    }

    /// Why the target may not be read (`write` false) or written under
    /// ZWINGER_GRANTS' deny lists, if it may not. A deny path matches by its
    /// case-folded, normalized path and by the file identity of the path and
    /// of the directories held on the way to the target. A write is refused
    /// under deny_read whatever the grants say; the read grant exception
    /// inside deny_read applies to reads only.
    fn zw_denied(&self, t: &Target, write: bool) -> Option<GrantErr> {
        if self.zw_read_paths.is_empty() && self.zw_write_paths.is_empty() {
            return None;
        }
        let own = t.own_id();
        let hit = |paths: &[Vec<String>], ids: &[FileId]| {
            let f = fold(&t.path);
            paths.iter().any(|d| f.starts_with(d))
                || t.chain.iter().any(|c| ids.contains(c))
                || own.is_some_and(|id| ids.contains(&id))
        };
        if !self.zw_read_paths.is_empty() {
            let ids = self.zw_read_ids();
            // The deny_read path itself is never read or written.
            let itself = own.is_some_and(|id| ids.contains(&id));
            if itself
                || (hit(&self.deny_read_folded, &ids) && (write || !self.read_exception(&t.path)))
            {
                return Some(GrantErr::DenyRead);
            }
        }
        if write
            && !self.zw_write_paths.is_empty()
            && hit(&self.deny_write_folded, &self.zw_write_ids())
        {
            return Some(GrantErr::DenyWrite);
        }
        None
    }

    /// True when the physical path `p` is a deny_read or deny_write path or
    /// one of its ancestors: removing, moving or replacing it as a whole
    /// would take the denied path along.
    fn on_the_way_to_zw_deny(&self, p: &Path) -> bool {
        let p = fold(p);
        self.deny_read_folded
            .iter()
            .chain(&self.deny_write_folded)
            .any(|d| d.starts_with(&p))
    }

    /// True when the configured grant `p` is a denied path or lies inside
    /// one (checked once, when the session starts).
    fn grant_denied(&self, p: &Path) -> bool {
        if self.under_deny(p) {
            return true;
        }
        let ids = self.deny_ids();
        !ids.is_empty() && p.ancestors().filter_map(own_id).any(|id| ids.contains(&id))
    }

    /// True when the physical path `p` is a denied path or lies under one,
    /// compared component by component on case-folded names ([`fold`]): a
    /// case-insensitive file system (APFS by default) treats `KEYS` and
    /// `keys` as one name, and a name that does not exist yet has no
    /// identity to compare. On a case-sensitive file system this also
    /// refuses a distinct name that differs from a denied one only in case.
    fn under_deny(&self, p: &Path) -> bool {
        if self.deny_folded.is_empty() {
            return false;
        }
        let p = fold(p);
        self.deny_folded.iter().any(|d| p.starts_with(d))
    }

    /// True when the physical path `p` is a denied path or one of its
    /// ancestors, compared on case-folded names like [`Grants::under_deny`].
    fn on_the_way_to_deny(&self, p: &Path) -> bool {
        if self.deny_folded.is_empty() {
            return false;
        }
        let p = fold(p);
        self.deny_folded.iter().any(|d| d.starts_with(&p))
    }

    /// The identities of the denied paths: read now, and those they had
    /// when the session started.
    fn deny_ids(&self) -> Vec<FileId> {
        let mut v = self.start_ids.clone();
        for id in self.deny.iter().filter_map(|d| target_id(d)) {
            if !v.contains(&id) {
                v.push(id);
            }
        }
        v
    }

    /// The identities of every directory and symlink on a denied path, now
    /// and when the session started.
    fn protected_ids(&self) -> Vec<FileId> {
        let mut v = self.start_protected.clone();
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
        if self.under_deny(&t.path) {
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

    /// True when `p` is a grant root or one of its ancestors (the
    /// directories on the way to a grant from `/`).
    fn on_the_way(&self, p: &Path) -> bool {
        self.roots.iter().any(|r| r.starts_with(p))
    }

    /// The gate a resolution under these grants passes every lookup
    /// through.
    fn gate(&self) -> Gate<'_> {
        Gate {
            g: self,
            deny_ids: self.deny_ids(),
            zw_read_ids: self.zw_read_ids(),
        }
    }

    /// The descriptor walk under these grants (see [`walk`]).
    fn resolve(&self, cwd: &Path, p: &Path, follow_last: bool) -> Result<Target, GrantErr> {
        walk(Some(&self.gate()), cwd, p, follow_last)
    }

    /// Whether the target may be read (`write` false) or written: inside a
    /// grant of that access and not denied. A path outside every grant is
    /// not probed further.
    fn verdict(&self, t: &Target, write: bool) -> Result<(), GrantErr> {
        if !self.in_grants(&t.path, write) {
            Err(GrantErr::Outside)
        } else if self.denied(t) {
            Err(GrantErr::Reserved)
        } else if let Some(e) = self.zw_denied(t, write) {
            Err(e)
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
        // A deny_read path itself is never opened (a read grant inside it
        // names other objects).
        if !self.zw_read_paths.is_empty() && self.zw_read_ids().contains(&id) {
            return Err(FsErr::Grant(GrantErr::DenyRead));
        }
        Ok(())
    }

    /// Resolves an operand for reading and checks it against the grants.
    pub fn check_read(&self, cwd: &Path, arg: &str) -> Result<Target, GrantErr> {
        let t = self.resolve(cwd, Path::new(arg), true)?;
        self.verdict(&t, false).map(|()| t)
    }

    /// Resolves the entry `name` of a held directory (following it if it is
    /// a symlink, from that directory) and checks it for reading: a
    /// recursive walk follows a link without spelling its path again.
    pub fn check_read_in(&self, d: &DirH, name: &OsStr) -> Result<Target, GrantErr> {
        let t = walk_from(Some(&self.gate()), Some(d), Path::new(name), true)?;
        self.verdict(&t, false).map(|()| t)
    }

    /// True when the physical path `p` lies inside a grant that allows
    /// reading (no denial considered, nothing probed).
    pub fn readable_path(&self, p: &Path) -> bool {
        self.in_grants(p, false) && !self.under_deny(p) && !self.read_denied(p)
    }

    /// True when the existing path `p` may be shown to the user by name
    /// (the prompt's file name completion): it resolves inside a grant that
    /// allows reading, and neither it nor a directory on its way is denied,
    /// by path or by identity, as listings judge their entries. Outside the
    /// run, so it may resolve `p` with the process's own lookups.
    pub fn visible(&self, p: &Path) -> bool {
        let Ok(c) = p.canonicalize() else {
            return false;
        };
        if !self.readable_path(&c) {
            return false;
        }
        let deny = self.deny_ids();
        let zw = if self.zw_read_paths.is_empty() {
            Vec::new()
        } else {
            self.zw_read_ids()
        };
        let exception = self.read_exception(&c);
        let own = [own_id(p), own_id(&c)];
        if own
            .iter()
            .flatten()
            .any(|id| deny.contains(id) || zw.contains(id))
        {
            return false;
        }
        !c.ancestors()
            .skip(1)
            .filter_map(own_id)
            .any(|id| deny.contains(&id) || (zw.contains(&id) && !exception))
    }

    /// Resolves an operand without following a final symlink and checks it
    /// for reading (the link itself: `ls -l`, globbing).
    pub fn check_read_nofollow(&self, cwd: &Path, arg: &str) -> Result<Target, GrantErr> {
        let t = self.resolve(cwd, Path::new(arg), false)?;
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
        let nofollow = self.resolve(cwd, p, false)?;
        if follow_last && nofollow.raw_lstat().is_some_and(|m| m.is_symlink()) {
            // Judge the link only if it lies inside the grants
            // (nothing outside is probed). A loop or a target outside
            // is reported as such, any other link as a symlink.
            self.verdict(&nofollow, true)?;
            return Err(match self.resolve(cwd, p, true) {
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
        let t = walk(None, cwd, Path::new("."), true).map_err(|e| match e {
            GrantErr::Io(e) => io::Error::from(e),
            _ => io::Error::from(Errno::LOOP),
        })?;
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
        if self.on_the_way_to_deny(&t.path) {
            return true;
        }
        let Some(id) = t.own_id() else {
            return false;
        };
        self.protected_ids().contains(&id)
    }

    /// True when the target is the working directory `cwd` or a grant root,
    /// or a directory holding one of them, so removing it as a whole would
    /// take the session's own directory or a grant root along. Compared by
    /// identity (device and inode) against the identities recorded when the
    /// session started and at the last `cd`, and those read now
    /// ([`Grants::root_stop_ids`]), as for the denied paths: a `..`, a
    /// symlink, another spelling or a move during the session reaches the
    /// same answer.
    pub fn holds_root(&self, t: &Target, cwd: &Path) -> bool {
        t.own_id()
            .is_some_and(|id| self.root_stop_ids(cwd).contains(&id))
    }

    /// Why removing, moving or replacing the target as a whole is refused,
    /// if it is: it holds kapsel's key or cache ([`Grants::holds_denied`]),
    /// or it is a deny_read or deny_write path of ZWINGER_GRANTS or on the
    /// way to one: by path, or by identity against every deny path and every
    /// directory and symlink on the way to one.
    pub fn holds(&self, t: &Target) -> Option<GrantErr> {
        if self.holds_denied(t) {
            Some(GrantErr::Contains)
        } else if self.on_the_way_to_zw_deny(&t.path)
            || (!(self.zw_read_paths.is_empty() && self.zw_write_paths.is_empty())
                && t.own_id()
                    .is_some_and(|id| self.zw_protected_ids().contains(&id)))
        {
            Some(GrantErr::HoldsDenied)
        } else {
            None
        }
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

    /// Opens the object for reading without waiting (`O_NONBLOCK`), and
    /// returns it with the metadata of what was opened (`fstat` on the
    /// descriptor, so the type is that of the object read, whatever the
    /// name held before). Anything but a FIFO is switched back to blocking
    /// reads; a FIFO is left non-blocking (the caller decides).
    fn open_read_nb(&self, g: &Grants) -> Result<(OwnedFd, Meta), FsErr> {
        let (dir, name) = self.entry()?;
        let fd = rustix::fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
            Mode::empty(),
        )?;
        g.check_opened(&fd)?;
        let m = Meta(rustix::fs::fstat(&fd)?);
        if m.file_type() != FileType::Fifo {
            let fl = rustix::fs::fcntl_getfl(&fd)?;
            rustix::fs::fcntl_setfl(&fd, fl - OFlags::NONBLOCK)?;
        }
        Ok((fd, m))
    }

    /// Opens the object for reading. A FIFO is read as the shell reads
    /// one: the open waits for a writer. It is opened again, blocking, in
    /// the held directory, and used only if it is the same FIFO.
    pub fn open_read(&self, g: &Grants) -> Result<File, FsErr> {
        let (fd, m) = self.open_read_nb(g)?;
        if m.file_type() != FileType::Fifo {
            return Ok(File::from(fd));
        }
        let (dir, name) = self.entry()?;
        let again = rustix::fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY,
            Mode::empty(),
        )?;
        if fstat_id(&again)? != m.id() {
            return Err(FsErr::Grant(GrantErr::Moved));
        }
        drop(fd);
        Ok(File::from(again))
    }

    /// Opens a regular file for reading: the type is judged on the opened
    /// descriptor, and the open never waits (a FIFO swapped in for the
    /// file is refused, not waited on). Returns None for anything but a
    /// regular file.
    pub fn open_read_file(&self, g: &Grants) -> Result<Option<File>, FsErr> {
        let (fd, m) = self.open_read_nb(g)?;
        Ok(m.is_file().then(|| File::from(fd)))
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
        // `/` is named `.` in itself: its identity is already the chain's.
        if name != "." {
            chain.push(id);
        }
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
    pub fn remove_tree(&self, g: &Grants, cwd: &Path) -> Result<(), FsErr> {
        let (dir, name) = self.entry()?;
        let mut stop = g.deny_ids();
        stop.extend(g.protected_ids());
        let roots = g.root_stop_ids(cwd);
        let (fd, id) = open_subdir(dir, name)?;
        if stop.contains(&id) {
            return Err(FsErr::Grant(GrantErr::Contains));
        }
        if roots.contains(&id) {
            return Err(FsErr::Grant(GrantErr::HoldsRoot));
        }
        let mut chain = self.chain.clone();
        chain.push(id);
        let mut d = DirH {
            fd: Arc::new(fd),
            path: self.path.clone(),
            chain,
        };
        remove_contents(&mut d, &stop, &roots)?;
        drop(d);
        rustix::fs::unlinkat(dir, name, AtFlags::REMOVEDIR)?;
        Ok(())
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
            // Short whatever the name's length (a name near NAME_MAX
            // must still be editable).
            let tmp = format!(".kapsel-{}-{n}.tmp", std::process::id());
            let tmp = OsStr::new(&tmp);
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

    /// True when both exist and are the same file: the same physical path
    /// or the same identity (a hard link is the same file, as GNU cp and mv
    /// say).
    pub fn same_file(&self, other: &Target) -> bool {
        let (Some(a), Some(b)) = (self.raw_lstat(), other.raw_lstat()) else {
            return false;
        };
        self.path == other.path || a.id() == b.id()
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

/// Empties the directory `d` by descriptor, depth first, holding one
/// directory open at a time: a subdirectory is entered from `d` and left
/// through its verified `..`. Symlinks are removed, never followed; a
/// directory in `stop` (on the way to a denied path) stops the removal.
/// Iterative: the names still to remove at each level are kept on the
/// heap, so the depth of the tree does not reach the native stack.
fn remove_contents(d: &mut DirH, stop: &[FileId], roots: &[FileId]) -> Result<(), FsErr> {
    // Per level: the names left to remove, and the level's own name in
    // its parent (None for `d` itself).
    let mut levels: Vec<(Vec<OsString>, Option<OsString>)> = vec![(read_names(&d.fd)?, None)];
    while let Some((names, _)) = levels.last_mut() {
        let Some(n) = names.pop() else {
            let (_, own) = levels.pop().expect("a level");
            if let Some(own) = own {
                d.up()?;
                rustix::fs::unlinkat(&*d.fd, &own, AtFlags::REMOVEDIR)?;
            }
            continue;
        };
        let st = lstat_at(&*d.fd, &n)?;
        if Meta(st).is_dir() {
            let id = d.down_raw(&n)?;
            if stop.contains(&id) {
                return Err(FsErr::Grant(GrantErr::Contains));
            }
            // A grant root or working directory moved inside the tree.
            if roots.contains(&id) {
                return Err(FsErr::Grant(GrantErr::HoldsRoot));
            }
            levels.push((read_names(&d.fd)?, Some(n)));
        } else {
            rustix::fs::unlinkat(&*d.fd, &n, AtFlags::empty())?;
        }
    }
    Ok(())
}

impl DirH {
    /// The directory's physical path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The directory's identity.
    pub fn id(&self) -> FileId {
        self.chain.last().copied().unwrap_or_default()
    }

    /// The directory's entries, denied ones (by path or identity) left out.
    pub fn list(&self, g: &Grants) -> Result<Vec<OsString>, FsErr> {
        let names = read_names(&self.fd)?;
        if g.deny.is_empty() && g.deny_read_folded.is_empty() {
            return Ok(names);
        }
        let mut ids = g.deny_ids();
        // A deny_read entry is left out too, by path or identity, so
        // listings and recursive walks (grep -r, cp -r) pass it by.
        if !g.zw_read_paths.is_empty() {
            ids.extend(g.zw_read_ids());
        }
        Ok(names
            .into_iter()
            .filter(|n| {
                let p = self.path.join(n);
                !(g.under_deny(&p)
                    || g.read_denied(&p)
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

    fn down_raw(&mut self, name: &OsStr) -> Result<FileId, FsErr> {
        let (fd, id) = open_subdir(&*self.fd, name)?;
        self.fd = Arc::new(fd);
        self.path.push(name);
        self.chain.push(id);
        Ok(id)
    }

    /// Moves to the subdirectory `name` (never through a symlink). The
    /// descriptor of this directory is released: a recursive walk holds
    /// one directory open whatever its depth, and [`DirH::up`] comes back.
    pub fn down(&mut self, g: &Grants, name: &OsStr) -> Result<FileId, FsErr> {
        let (fd, id) = open_subdir(&*self.fd, name)?;
        if g.deny_ids().contains(&id) {
            return Err(FsErr::Grant(GrantErr::Reserved));
        }
        self.fd = Arc::new(fd);
        self.path.push(name);
        self.chain.push(id);
        Ok(id)
    }

    /// Moves back to the parent directory recorded by [`DirH::down`]: `..`
    /// of the held directory, which must be that same directory (fails
    /// closed if it was moved meanwhile).
    pub fn up(&mut self) -> Result<(), FsErr> {
        let n = self.chain.len();
        if n < 2 {
            return Err(FsErr::Grant(GrantErr::Moved));
        }
        self.fd = Arc::new(open_parent(&self.fd, self.chain[n - 2])?);
        self.path.pop();
        self.chain.pop();
        Ok(())
    }

    /// Where this directory is, to come back to it with [`DirH::reopen`]
    /// after its descriptor is released.
    pub fn mark(&self) -> (PathBuf, Vec<FileId>) {
        (self.path.clone(), self.chain.clone())
    }

    /// Opens again the directory [`DirH::mark`] recorded: from `/` by its
    /// physical path, every directory on the way checked against the
    /// identity recorded for it (anything else fails closed).
    pub fn reopen(mark: (PathBuf, Vec<FileId>)) -> Result<DirH, FsErr> {
        let (path, chain) = mark;
        let names = normal_names(&path);
        if names.len() + 1 != chain.len() {
            return Err(FsErr::Grant(GrantErr::Moved));
        }
        let mut fd = open_root()?;
        if fstat_id(&fd)? != chain[0] {
            return Err(FsErr::Grant(GrantErr::Moved));
        }
        for (n, want) in names.iter().zip(&chain[1..]) {
            let (next, id) = open_subdir(&fd, n)?;
            if id != *want {
                return Err(FsErr::Grant(GrantErr::Moved));
            }
            fd = next;
        }
        Ok(DirH {
            fd: Arc::new(fd),
            path,
            chain,
        })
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

    /// The identities of the denied paths taken when the session started
    /// stay denied: renaming the directory that holds the key directory
    /// during the session does not make the key readable under the new
    /// name, nor through a hard link.
    #[test]
    fn denied_identities_from_the_start_stay_denied() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("home/keys")).unwrap();
        std::fs::write(root.join("home/keys/kapsel.key"), "secret").unwrap();
        let set = GrantSet {
            read_write: vec![root.clone()],
            deny: vec![root.join("home/keys"), root.join("home/keys/kapsel.key")],
            ..Default::default()
        };
        let g = Grants::new(&set).unwrap();
        std::fs::rename(root.join("home"), root.join("moved")).unwrap();
        std::fs::hard_link(root.join("moved/keys/kapsel.key"), root.join("hk")).unwrap();
        for p in ["moved/keys/kapsel.key", "moved/keys", "hk"] {
            assert_eq!(
                g.check_read(&root, p).err(),
                Some(GrantErr::Reserved),
                "{p}"
            );
        }
        let holds = |p: &str| g.holds_denied(&g.check_write(&root, p, false).unwrap());
        assert!(holds("moved"));
        // The key file named by its own path is denied wherever it is
        // linked, also in a session that starts after the link exists.
        std::fs::rename(root.join("moved"), root.join("home")).unwrap();
        let g = Grants::new(&set).unwrap();
        assert_eq!(g.check_read(&root, "hk").err(), Some(GrantErr::Reserved));
        assert!(g.check_read(&root, "hk").is_err());
    }

    /// The folded comparison: every case spelling of a denied name, and the
    /// non-ASCII characters that fold or decompose to its letters, compare
    /// equal; other names do not.
    #[test]
    fn deny_comparison_is_case_folded() {
        let f = |s: &str| fold(Path::new(s));
        assert_eq!(f("/H/Kh/KEYS"), f("/h/kh/keys"));
        assert_eq!(f("/h/Kapsel.Key"), f("/h/kapsel.key"));
        // Kelvin sign, long s, Latin ligature st
        assert_eq!(f("/h/\u{212A}EYS"), f("/h/keys"));
        assert_eq!(f("/h/key\u{017F}"), f("/h/keys"));
        assert_eq!(f("/h/te\u{FB06}"), f("/h/test"));
        // Groups of names APFS treats as one.
        for same in [
            &["\u{B5}", "\u{39C}", "\u{3BC}"][..],
            &["\u{DF}", "\u{1E9E}", "SS", "ss"],
            &["\u{149}", "\u{2BC}N"],
            &["\u{345}", "\u{399}", "\u{3B9}", "\u{1FBE}"],
            &["\u{3A3}", "\u{3C2}", "\u{3C3}"],
            &["\u{398}", "\u{3B8}", "\u{3D1}", "\u{3F4}"],
            &["\u{422}", "\u{442}", "\u{1C84}", "\u{1C85}"],
            &["\u{587}", "\u{535}\u{552}"],
            &["\u{1C88}", "\u{A64A}", "\u{A64B}"],
            &["\u{1E60}", "\u{1E9B}", "s\u{307}", "\u{17F}\u{307}"],
            &["\u{1F82}", "\u{1F8A}", "\u{391}\u{313}\u{300}\u{399}"],
            &["\u{FB03}", "FFI", "ffi"],
            &["\u{37E}", ";"],
            &["\u{1FEF}", "`"],
            &["\u{E9}", "e\u{301}", "\u{C9}"],
        ] {
            for s in same {
                assert_eq!(
                    f(&format!("/h/x{s}y")),
                    f(&format!("/h/x{}y", same[0])),
                    "{s:?}"
                );
            }
        }
        for c in '\u{80}'..=char::MAX {
            if c.to_uppercase().eq([c]) && c.to_lowercase().eq([c]) {
                continue;
            }
            let of = |s: String| f(&format!("/{s}"));
            assert_eq!(of(c.to_uppercase().collect()), of(c.into()), "{c:?}");
            assert_eq!(of(c.to_lowercase().collect()), of(c.into()), "{c:?}");
        }
        assert_eq!(f("/a/../b"), vec!["a", "..", "b"]);
        assert_ne!(f("/h/keys2"), f("/h/keys"));
        assert_ne!(f("/h/kéys"), f("/h/keys"));

        let set = GrantSet {
            read_write: vec![PathBuf::from("/")],
            ..Default::default()
        };
        let mut g = Grants::new(&set).unwrap();
        g.deny = vec![PathBuf::from("/w/kh/keys"), PathBuf::from("/w/k.pem")];
        g.deny_folded = g.deny.iter().map(|d| fold(d)).collect();
        for p in [
            "/w/kh/keys",
            "/w/kh/KEYS",
            "/w/KH/Keys/kapsel.key",
            "/W/kh/kEyS/x/y",
            "/w/K.PEM",
            "/w/kh/\u{212A}eys",
        ] {
            assert!(g.under_deny(Path::new(p)), "{p}");
        }
        for p in ["/w/kh/keys2", "/w/kh", "/w/kh/key", "/w/k.pem2", "/w"] {
            assert!(!g.under_deny(Path::new(p)), "{p}");
        }
        for p in ["/w", "/W/KH", "/w/kh/KEYS", "/"] {
            assert!(g.on_the_way_to_deny(Path::new(p)), "{p}");
        }
        assert!(!g.on_the_way_to_deny(Path::new("/w/kh/keys/x")));
        assert!(!g.on_the_way_to_deny(Path::new("/w/other")));
    }

    /// Asks the file system this test runs on which names it treats as one:
    /// they must fold to one string. Red when a macOS version adds a pair.
    #[cfg(target_os = "macos")]
    #[test]
    fn names_the_file_system_joins_fold_to_one() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::os::unix::fs::MetadataExt;
        use unicode_normalization::UnicodeNormalization;
        let dir = tempfile::tempdir().unwrap();
        let mut names: BTreeSet<String> =
            ["ss", "st", "ffi", "k", "K", ";", "\u{37E}", "`", "\u{1FEF}"]
                .map(String::from)
                .into();
        for c in '\u{80}'..=char::MAX {
            let (lower, upper): (String, String) =
                (c.to_lowercase().collect(), c.to_uppercase().collect());
            let one = String::from(c);
            if lower != one || upper != one {
                names.extend([lower.nfd().collect(), upper.nfd().collect(), one]);
            }
        }
        let mut same: BTreeMap<u64, Vec<&str>> = BTreeMap::new();
        for n in &names {
            // APFS refuses names with characters it does not know.
            let open = std::fs::File::options()
                .create(true)
                .append(true)
                .open(dir.path().join(n));
            if let Ok(f) = open {
                same.entry(f.metadata().unwrap().ino()).or_default().push(n);
            }
        }
        let asked: usize = same.values().map(Vec::len).sum();
        assert!(asked * 100 > names.len() * 99, "{asked} of {}", names.len());
        let apart = |by: &dyn Fn(&str) -> String| -> Vec<&Vec<&str>> {
            let differ = |g: &&Vec<&str>| g.iter().any(|n| by(n) != by(g[0]));
            same.values().filter(differ).collect()
        };
        // Control: lower case alone misses some (71 groups on macOS 27.3).
        let lower = apart(&|n| n.to_lowercase().nfd().collect());
        if same.len() == asked {
            eprintln!("a case-sensitive file system: nothing to compare");
            return;
        }
        assert!(lower.len() > 50, "{}", lower.len());
        let missed = apart(&|n| fold_name(OsStr::new(n)));
        assert!(missed.is_empty(), "{missed:?}");
    }

    /// A denied directory that does not exist yet is refused under every
    /// case spelling, for reading, writing and creating (mkdir, rename
    /// destination), and listings leave such spellings out.
    #[test]
    fn a_missing_denied_path_is_refused_under_any_case() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("kh")).unwrap();
        let set = GrantSet {
            read_write: vec![root.clone()],
            deny: vec![root.join("kh/keys"), root.join("kh/cache")],
            ..Default::default()
        };
        let g = Grants::new(&set).unwrap();
        for p in [
            "kh/KEYS",
            "kh/Keys",
            "kh/keys",
            "kh/CACHE",
            "KH/KEYS/kapsel.key",
            "kh/KEYS/Kapsel.Key",
        ] {
            assert_eq!(
                g.check_write(&root, p, true).err(),
                Some(GrantErr::Reserved),
                "{p}"
            );
            assert_eq!(
                g.check_write(&root, p, false).err(),
                Some(GrantErr::Reserved),
                "{p}"
            );
        }
        // An ancestor spelled in another case is on the way to the denied path.
        let t = g.check_write(&root, "kh", false).unwrap();
        assert!(g.holds_denied(&t));
    }

    /// A walked-down directory is left through `..` only when `..` is the
    /// directory recorded on the way down: one moved meanwhile fails closed.
    #[test]
    fn a_moved_directory_is_not_climbed_out_of() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("x/y/z")).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        let set = GrantSet {
            read_write: vec![root.clone()],
            ..Default::default()
        };
        let g = Grants::new(&set).unwrap();
        let mut d = g.check_read(&root, "x/y").unwrap().open_dir(&g).unwrap();
        d.down(&g, OsStr::new("z")).unwrap();
        d.up().unwrap();
        assert_eq!(d.path(), root.join("x/y"));
        d.down(&g, OsStr::new("z")).unwrap();
        let mark = d.mark();
        // z moves to another parent: its `..` is no longer x/y.
        std::fs::rename(root.join("x/y/z"), root.join("other/z")).unwrap();
        assert!(matches!(d.up(), Err(FsErr::Grant(GrantErr::Moved))));
        // Another directory now at x/y/z is not the one recorded.
        std::fs::create_dir(root.join("x/y/z")).unwrap();
        assert!(matches!(
            DirH::reopen(mark),
            Err(FsErr::Grant(GrantErr::Moved))
        ));
    }

    /// A symlink replaced by a regular file between its lstat and its
    /// readlink is looked at again, never reported as a symlink loop.
    #[test]
    fn a_link_replaced_during_resolution_is_not_a_loop() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("f"), "x").unwrap();
        let set = GrantSet {
            read_write: vec![root.clone()],
            ..Default::default()
        };
        let g = Grants::new(&set).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flipper = {
            let (root, stop) = (root.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut i = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let tmp = root.join(format!("t{i}"));
                    if i.is_multiple_of(2) {
                        std::os::unix::fs::symlink("f", &tmp).unwrap();
                    } else {
                        std::fs::write(&tmp, "y").unwrap();
                    }
                    std::fs::rename(&tmp, root.join("l")).unwrap();
                    i += 1;
                }
            })
        };
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(2) {
            assert_ne!(g.check_read(&root, "l").err(), Some(GrantErr::Loop));
        }
        stop.store(true, Ordering::Relaxed);
        flipper.join().unwrap();
        // A readlink that fails for another reason reports its errno.
        assert_eq!(GrantErr::Io(Errno::MFILE).class(), ErrorClass::Io);
        assert_eq!(GrantErr::Io(Errno::MFILE).reason(), "Too many open files");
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
