//! Path resolution and grant checks (REQ-KS-022, fail closed).
//!
//! Rules, settled in the TinyGo component (tinygo/security.go, GHSA-f5c6-8h5q-6486
//! and GHSA-hm34-86h8-vwx2):
//! - `..` is applied after the symlinks before it are followed (as the kernel does);
//! - `resolve` expands every symlink on the way, dangling ones included, and
//!   fails (denies) on a loop instead of guessing;
//! - nothing is written through an existing symlink in the final component;
//! - a path outside every grant is treated as if it did not exist: no probe
//!   (`stat`, `readdir`) runs on it.
//! - a denied path (`GrantSet::deny`: kapsel's signing key and module cache)
//!   is outside the grants whatever grant would cover it. The check is on the
//!   resolved physical path and on file identity (device and inode), so a
//!   symlink, a `..`, a hard link or another spelling of the same directory
//!   (a case-insensitive file system) reaches the same answer. No grant may
//!   be a denied path or lie inside one. Every path a built-in touches passes
//!   `can_read` or `can_write`, so that is where the carve-out applies;
//!   directory listings leave denied entries out, and removing, moving or
//!   replacing as a whole a path on the way to a denied path is refused.

use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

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

/// A file's identity: device and inode.
type FileId = (u64, u64);

/// The identity of `p` itself (a final symlink is not followed).
fn own_id(p: &Path) -> Option<FileId> {
    std::fs::symlink_metadata(p)
        .ok()
        .map(|m| (m.dev(), m.ino()))
}

/// The identity of what `p` names (every symlink followed).
fn target_id(p: &Path) -> Option<FileId> {
    std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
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
            resolve(Path::new("/"), p)
                .map_err(|e| HostError(format!("grant {}: {}", p.display(), e.reason())))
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
            if g.is_denied(p) {
                return Err(HostError(format!(
                    "grant {}: inside kapsel's signing key or module cache directory, \
                     which no run may reach",
                    p.display()
                )));
            }
        }
        Ok(g)
    }

    /// True when `resolved` is a denied path or lies inside one: by path, or
    /// by the identity of the path or one of its ancestors.
    pub fn is_denied(&self, resolved: &Path) -> bool {
        if self.deny.is_empty() {
            return false;
        }
        if self.deny.iter().any(|d| resolved.starts_with(d)) {
            return true;
        }
        let ids: Vec<FileId> = self.deny.iter().filter_map(|d| target_id(d)).collect();
        !ids.is_empty()
            && resolved
                .ancestors()
                .filter_map(own_id)
                .any(|id| ids.contains(&id))
    }

    /// True when `resolved` is a denied path or on the way to one, so that
    /// removing, moving or replacing it as a whole would take a denied path
    /// along. By path, or by identity against every directory and symlink
    /// on a denied path.
    pub fn holds_denied(&self, resolved: &Path) -> bool {
        if self.deny.iter().any(|d| d.starts_with(resolved)) {
            return true;
        }
        let Some(id) = own_id(resolved) else {
            return false;
        };
        self.deny.iter().any(|d| {
            d.ancestors()
                .any(|a| own_id(a) == Some(id) || target_id(a) == Some(id))
        })
    }

    /// Whether `resolved` may be written: inside a read-write grant and not
    /// denied. A path outside every grant is not probed further.
    pub fn write_verdict(&self, resolved: &Path) -> Result<(), GrantErr> {
        if !self
            .read_write
            .iter()
            .chain(&self.paths_write)
            .any(|g| resolved.starts_with(g))
        {
            Err(GrantErr::Outside)
        } else if self.is_denied(resolved) {
            Err(GrantErr::Reserved)
        } else {
            Ok(())
        }
    }

    /// Whether `resolved` may be read: inside any grant and not denied. A
    /// path outside every grant is not probed further.
    pub fn read_verdict(&self, resolved: &Path) -> Result<(), GrantErr> {
        if !(self.read_write.iter().chain(&self.paths_write))
            .chain(&self.read_only)
            .chain(&self.paths_read)
            .any(|g| resolved.starts_with(g))
        {
            Err(GrantErr::Outside)
        } else if self.is_denied(resolved) {
            Err(GrantErr::Reserved)
        } else {
            Ok(())
        }
    }

    pub fn can_read(&self, resolved: &Path) -> bool {
        self.read_verdict(resolved).is_ok()
    }

    /// Resolves an operand for reading and checks it against the grants.
    pub fn check_read(&self, cwd: &Path, arg: &str) -> Result<PathBuf, GrantErr> {
        let r = resolve(cwd, Path::new(arg))?;
        self.read_verdict(&r).map(|()| r)
    }

    /// Resolves an operand for writing. With `follow_last`, an existing
    /// symlink in the last component is refused (it would be written through);
    /// without it, the link itself is the target (rm, mv).
    pub fn check_write(
        &self,
        cwd: &Path,
        arg: &str,
        follow_last: bool,
    ) -> Result<PathBuf, GrantErr> {
        let p = Path::new(arg);
        let nofollow = resolve_nofollow_last(cwd, p)?;
        if follow_last {
            if let Ok(md) = std::fs::symlink_metadata(&nofollow)
                && md.file_type().is_symlink()
            {
                // Judge the link only if it lies inside the grants
                // (nothing outside is probed). A loop or a target outside
                // is reported as such, any other link as a symlink.
                self.write_verdict(&nofollow)?;
                return Err(match resolve(cwd, p) {
                    Err(e) => e,
                    Ok(r) => self.write_verdict(&r).err().unwrap_or(GrantErr::Symlink),
                });
            }
            let r = resolve(cwd, p)?;
            self.write_verdict(&r).map(|()| r)
        } else {
            self.write_verdict(&nofollow).map(|()| nofollow)
        }
    }

    /// Checks an absolute destination during a recursive copy: its parent
    /// must resolve inside a read-write grant and the entry itself must not
    /// be an existing symlink.
    pub fn check_dest_abs(&self, dst: &Path) -> Result<(), GrantErr> {
        let parent = dst.parent().unwrap_or(Path::new("/"));
        let name = dst.file_name().ok_or(GrantErr::Outside)?;
        let rp = resolve(Path::new("/"), parent)?;
        let full = rp.join(name);
        self.write_verdict(&full)?;
        if let Ok(md) = std::fs::symlink_metadata(&full)
            && md.file_type().is_symlink()
        {
            return Err(GrantErr::Symlink);
        }
        Ok(())
    }
}

/// Resolves `path` (made absolute against `cwd`) following every symlink.
/// Components that do not exist are kept as written. More than 40 links, or an
/// unreadable link, is an error (the caller denies).
pub fn resolve(cwd: &Path, path: &Path) -> Result<PathBuf, GrantErr> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let mut pending: Vec<OsString> = Vec::new();
    let mut cur = PathBuf::from("/");
    let push_comps = |pending: &mut Vec<OsString>, p: &Path| {
        let mut v: Vec<OsString> = p
            .components()
            .map(|c| match c {
                Component::RootDir => OsString::from("/"),
                Component::CurDir => OsString::from("."),
                Component::ParentDir => OsString::from(".."),
                Component::Normal(n) => n.to_os_string(),
                Component::Prefix(p) => p.as_os_str().to_os_string(),
            })
            .collect();
        v.reverse();
        pending.extend(v);
    };
    push_comps(&mut pending, &abs);
    let mut links = 0;
    while let Some(c) = pending.pop() {
        if c == "/" {
            cur = PathBuf::from("/");
        } else if c == "." {
        } else if c == ".." {
            cur.pop();
        } else {
            let next = cur.join(&c);
            match std::fs::symlink_metadata(&next) {
                Ok(md) if md.file_type().is_symlink() => {
                    links += 1;
                    if links > 40 {
                        return Err(GrantErr::Loop);
                    }
                    let target = std::fs::read_link(&next).map_err(|_| GrantErr::Loop)?;
                    push_comps(&mut pending, &target);
                }
                _ => cur = next,
            }
        }
    }
    Ok(cur)
}

/// Like `resolve`, but a symlink in the last component is not followed.
pub fn resolve_nofollow_last(cwd: &Path, path: &Path) -> Result<PathBuf, GrantErr> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    match (abs.parent(), abs.components().next_back()) {
        (Some(parent), Some(Component::Normal(name))) => Ok(resolve(cwd, parent)?.join(name)),
        _ => resolve(cwd, &abs),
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
        assert_eq!(g.check_write(&root, "a", true), Err(GrantErr::Outside));
        assert_eq!(g.check_read(&root, "b"), Err(GrantErr::Outside));
        assert_eq!(g.check_read(&root, "."), Err(GrantErr::Outside));
        assert!(g.check_write(&root, "new.txt", true).is_ok());
        assert!(g.check_write(&root, "out/x/y", true).is_ok());
        assert!(g.check_read(&root, "out/x").is_ok());
        assert_eq!(g.check_write(&root, "outer", true), Err(GrantErr::Outside));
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
            assert_eq!(g.check_read(&root, p), Err(GrantErr::Reserved), "{p}");
            assert_eq!(
                g.check_write(&root, p, true),
                Err(GrantErr::Reserved),
                "{p}"
            );
        }
        assert!(g.check_read(&root, "home").is_ok());
        assert!(g.check_read(&root, "sub").is_ok());
        assert!(g.holds_denied(&root.join("home")));
        assert!(g.holds_denied(&root));
        assert!(!g.holds_denied(&root.join("sub")));
        // created after the grants were made, reached by another name
        std::fs::create_dir(root.join("home/cache")).unwrap();
        std::os::unix::fs::symlink("home/cache", root.join("cl")).unwrap();
        assert_eq!(g.check_read(&root, "cl/x"), Err(GrantErr::Reserved));
        // a symlink put on the way later still leads to the denied path
        std::fs::rename(root.join("home"), root.join("real")).unwrap();
        std::os::unix::fs::symlink("real", root.join("home")).unwrap();
        assert_eq!(g.check_read(&root, "real/keys/k"), Err(GrantErr::Reserved));
        assert!(g.holds_denied(&root.join("real")));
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
}
