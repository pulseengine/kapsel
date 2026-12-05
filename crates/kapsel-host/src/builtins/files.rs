//! mkdir rm cp mv ls
//!
//! Every path is a [`Target`] from the descriptor walk (grants.rs): the
//! object is created, opened, listed, removed or renamed through its held
//! parent directory, and trees are copied and removed by descriptor.

use std::ffi::{OsStr, OsString};
use std::path::Path;

use super::timefmt;
use super::{Ctx, Spec, getopt};
use crate::grants::{self, DirH, FsErr, Grants, Meta, Target, WMode};
use crate::runerr::ErrorClass;

/// One `ls -l` row: mode, links, owner, group, size, date, name.
type LsRow = (String, String, String, String, String, String, String);

pub fn mkdir(ctx: &mut Ctx, a: &[String]) -> i32 {
    let spec = Spec {
        short: "pv",
        long: &[("parents", 'p'), ("verbose", 'v')],
        numeric: false,
        supported: "-p -v",
    };
    let Ok(p) = getopt(ctx, a, &spec) else {
        return 2;
    };
    if p.operands.is_empty() {
        ctx.msg("missing operand");
        return 1;
    }
    let mut status = 0;
    for d in &p.operands {
        let Some(path) = ctx.wpath(d, true) else {
            status = 1;
            continue;
        };
        let r = if p.has('p') {
            path.mkdir_p(&ctx.sh.grants)
        } else {
            path.mkdir()
        };
        match r {
            Ok(()) => {
                if p.has('v') {
                    ctx.puts(&format!("mkdir: created directory '{d}'\n"));
                }
            }
            Err(FsErr::Grant(w)) => {
                ctx.deny_msg(d, w);
                status = 1;
            }
            Err(FsErr::Io(e)) => {
                ctx.io_fail(
                    d,
                    &format!(
                        "cannot create directory '{d}': {}",
                        crate::shell::errstr(&e)
                    ),
                    &e,
                );
                status = 1;
            }
        }
    }
    status
}

pub fn rm(ctx: &mut Ctx, a: &[String]) -> i32 {
    let spec = Spec {
        short: "rRfv",
        long: &[("recursive", 'r'), ("force", 'f'), ("verbose", 'v')],
        numeric: false,
        supported: "-r -R -f -v",
    };
    let Ok(p) = getopt(ctx, a, &spec) else {
        return 2;
    };
    let (rec, force) = (p.has('r') || p.has('R'), p.has('f'));
    if p.operands.is_empty() {
        if force {
            return 0;
        }
        ctx.msg("missing operand");
        return 1;
    }
    let mut status = 0;
    for f in &p.operands {
        let base = f.trim_end_matches('/');
        let last = base.rsplit('/').next().unwrap_or("");
        if last == "." || last == ".." {
            ctx.msg(&format!(
                "refusing to remove '.' or '..' directory: skipping '{f}'"
            ));
            status = 1;
            continue;
        }
        let Some(path) = ctx.wpath(if base.is_empty() { f } else { base }, false) else {
            status = 1;
            continue;
        };
        let md = match path.lstat(&ctx.sh.grants) {
            Ok(m) => m,
            Err(FsErr::Grant(w)) => {
                ctx.deny_msg(f, w);
                status = 1;
                continue;
            }
            Err(FsErr::Io(e)) => {
                if !(force && e.kind() == std::io::ErrorKind::NotFound) {
                    ctx.io_fail(
                        f,
                        &format!("cannot remove '{f}': {}", crate::shell::errstr(&e)),
                        &e,
                    );
                    status = 1;
                }
                continue;
            }
        };
        // A path on the way to a denied path (kapsel's key or cache) is
        // never removed, whether it is a directory or a symlink; nor one on
        // the way to a deny_read or deny_write path of ZWINGER_GRANTS.
        if let Some(why) = ctx.sh.grants.holds(&path) {
            ctx.deny_msg(f, why);
            status = 1;
            continue;
        }
        let r = if md.is_dir() {
            if !rec {
                ctx.msg(&format!("cannot remove '{f}': Is a directory"));
                status = 1;
                continue;
            }
            // Never the working directory, a grant root, or a directory
            // holding one, however the operand spells it (by identity).
            if ctx.sh.grants.holds_root(&path, &ctx.sh.cwd) {
                ctx.deny_msg(f, crate::grants::GrantErr::HoldsRoot);
                status = 1;
                continue;
            }
            path.remove_tree(&ctx.sh.grants, &ctx.sh.cwd)
        } else {
            path.remove_file()
        };
        match r {
            Ok(()) => {
                if p.has('v') {
                    ctx.puts(&format!("removed '{f}'\n"));
                }
            }
            Err(FsErr::Grant(w)) => {
                ctx.deny_msg(f, w);
                status = 1;
            }
            Err(FsErr::Io(e)) => {
                ctx.io_fail(
                    f,
                    &format!("cannot remove '{f}': {}", crate::shell::errstr(&e)),
                    &e,
                );
                status = 1;
            }
        }
    }
    status
}

fn ioe(e: std::io::Error) -> String {
    crate::shell::errstr(&e)
}

/// A failed copy.
enum CopyErr {
    /// A refusal: a ready `kapsel: path: reason` line and its class.
    Refused(String, ErrorClass),
    /// A complete message (after `cp: `).
    Msg(String),
    /// An I/O error's text, reported against the destination.
    Io(String),
}

/// A failed operation on `path` during a copy: a refusal as a ready
/// `kapsel: path: reason` line, an I/O error as its text.
fn fse(path: &Path, e: FsErr) -> CopyErr {
    match e {
        FsErr::Grant(grants::GrantErr::Io(e)) => CopyErr::Io(ioe(e.into())),
        FsErr::Grant(w) => CopyErr::Refused(
            format!("kapsel: {}: {}", path.display(), w.reason()),
            w.class(),
        ),
        FsErr::Io(e) => CopyErr::Io(ioe(e)),
    }
}

/// Checks one entry of a copy and copies it unless it is a directory; a
/// directory is created at the destination if missing, and true returned
/// (the caller descends).
fn copy_one(g: &Grants, src: &Target, dst: &Target) -> Result<bool, CopyErr> {
    let md = src.lstat(g).map_err(|e| fse(src.path(), e))?;
    let dest_check = g.check_dest(dst);
    if md.is_symlink() {
        // A relative target resolves differently at the destination than at
        // the source, where it would have been checked: never recreate links.
        return Err(CopyErr::Refused(
            format!(
                "kapsel: {}: refusing to copy a symlink",
                src.path().display()
            ),
            ErrorClass::Symlink,
        ));
    }
    dest_check.map_err(|w| match w {
        grants::GrantErr::Io(e) => CopyErr::Io(ioe(e.into())),
        w => CopyErr::Io(format!("'{}': {}", dst.path().display(), w.reason())),
    })?;
    if md.is_dir() {
        match dst.lstat(g) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(CopyErr::Io(format!(
                    "cannot overwrite non-directory '{}' with directory",
                    dst.path().display()
                )));
            }
            Err(_) => dst.mkdir().map_err(|e| fse(dst.path(), e))?,
        }
        return Ok(true);
    }
    if !md.is_file() {
        // A FIFO, socket or device: opening it could block or reach a
        // device; it is not copied.
        return Err(CopyErr::Msg(format!(
            "cannot copy special file '{}'",
            src.path().display()
        )));
    }
    // The type is judged again on the opened descriptor: the name may
    // have been replaced (by a FIFO, say) since the lstat above.
    let Some(mut inp) = src.open_read_file(g).map_err(|e| fse(src.path(), e))? else {
        return Err(CopyErr::Msg(format!(
            "cannot copy special file '{}'",
            src.path().display()
        )));
    };
    let mut out = dst
        .open_write(g, WMode::Keep)
        .map_err(|e| fse(dst.path(), e))?;
    // Nothing is truncated before it is known not to be the source itself
    // (a hard link to it).
    let (si, di) = (inp.metadata(), out.metadata());
    if let (Ok(si), Ok(di)) = (&si, &di) {
        use std::os::unix::fs::MetadataExt;
        if (si.dev(), si.ino()) == (di.dev(), di.ino()) {
            return Err(CopyErr::Msg(format!(
                "'{}' and '{}' are the same file",
                src.path().display(),
                dst.path().display()
            )));
        }
    }
    si.and(di).map_err(ioe).map_err(CopyErr::Io)?;
    out.set_len(0).map_err(ioe).map_err(CopyErr::Io)?;
    std::io::copy(&mut inp, &mut out)
        .map_err(ioe)
        .map_err(CopyErr::Io)?;
    Ok(false)
}

/// Copies `src` to `dst`, descending by descriptor and holding one source
/// and one destination directory open whatever the depth. Every entry
/// written is grant-checked, nothing is written through an existing
/// symlink, and a source symlink is never recreated.
fn copy_tree(g: &Grants, src: &Target, dst: &Target) -> Result<(), CopyErr> {
    if !copy_one(g, src, dst)? {
        return Ok(());
    }
    let mut sd = src.open_dir(g).map_err(|e| fse(src.path(), e))?;
    let mut dd = dst.open_dir(g).map_err(|e| fse(dst.path(), e))?;
    copy_dir(g, &mut sd, &mut dd)
}

/// Copies the entries of `sd` into `dd`, depth first in name order.
/// Iterative: the names still to copy at each level are kept on the heap,
/// so the depth of the tree does not reach the native stack.
fn copy_dir(g: &Grants, sd: &mut DirH, dd: &mut DirH) -> Result<(), CopyErr> {
    // The names of a directory, in reverse order so that `pop` yields
    // them sorted. A denied entry (kapsel's key or cache) does not exist
    // here.
    let names = |sd: &DirH| -> Result<Vec<OsString>, CopyErr> {
        let mut v = sd.list(g).map_err(|e| fse(sd.path(), e))?;
        v.sort();
        v.reverse();
        Ok(v)
    };
    let mut levels: Vec<Vec<OsString>> = vec![names(sd)?];
    while let Some(top) = levels.last_mut() {
        let Some(n) = top.pop() else {
            levels.pop();
            if !levels.is_empty() {
                sd.up().map_err(|e| fse(sd.path(), e))?;
                dd.up().map_err(|e| fse(dd.path(), e))?;
            }
            continue;
        };
        if copy_one(g, &sd.child(&n), &dd.child(&n))? {
            sd.down(g, &n).map_err(|e| fse(&sd.path().join(&n), e))?;
            dd.down(g, &n).map_err(|e| fse(&dd.path().join(&n), e))?;
            levels.push(names(sd)?);
        }
    }
    Ok(())
}

fn basename(arg: &str) -> Option<String> {
    Path::new(arg.trim_end_matches('/'))
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

pub fn cp(ctx: &mut Ctx, a: &[String]) -> i32 {
    let spec = Spec {
        short: "rRfv",
        long: &[("recursive", 'r'), ("force", 'f'), ("verbose", 'v')],
        numeric: false,
        supported: "-r -R -f -v",
    };
    let Ok(p) = getopt(ctx, a, &spec) else {
        return 2;
    };
    let rec = p.has('r') || p.has('R');
    transfer(ctx, &p.operands, false, rec, p.has('v'))
}

pub fn mv(ctx: &mut Ctx, a: &[String]) -> i32 {
    let spec = Spec {
        short: "fv",
        long: &[("force", 'f'), ("verbose", 'v')],
        numeric: false,
        supported: "-f -v",
    };
    let Ok(p) = getopt(ctx, a, &spec) else {
        return 2;
    };
    transfer(ctx, &p.operands, true, true, p.has('v'))
}

fn transfer(ctx: &mut Ctx, ops: &[String], moving: bool, rec: bool, verbose: bool) -> i32 {
    if ops.is_empty() {
        ctx.msg("missing file operand");
        return 1;
    }
    if ops.len() == 1 {
        let o = ops[0].clone();
        ctx.msg(&format!("missing destination file operand after '{o}'"));
        return 1;
    }
    let (srcs, dest) = ops.split_at(ops.len() - 1);
    let dest = &dest[0];
    let Some(dres) = ctx.wpath(dest, true) else {
        return 1;
    };
    let dest_is_dir = dres.lstat(&ctx.sh.grants).is_ok_and(|m| m.is_dir());
    if srcs.len() > 1 && !dest_is_dir {
        ctx.msg(&format!("target '{dest}' is not a directory"));
        return 1;
    }
    let mut status = 0;
    for s in srcs {
        let sres = if moving {
            ctx.wpath(s, false)
        } else {
            ctx.rpath(s)
        };
        let Some(sres) = sres else {
            status = 1;
            continue;
        };
        // Moving a tree that holds a denied path (kapsel's key or cache)
        // would take the denied path along.
        if let Some(why) = moving.then(|| ctx.sh.grants.holds(&sres)).flatten() {
            ctx.deny_msg(s, why);
            status = 1;
            continue;
        }
        let smd = match sres.lstat(&ctx.sh.grants) {
            Ok(m) => m,
            Err(FsErr::Grant(w)) => {
                ctx.deny_msg(s, w);
                status = 1;
                continue;
            }
            Err(FsErr::Io(e)) => {
                ctx.io_fail(
                    s,
                    &format!("cannot stat '{s}': {}", crate::shell::errstr(&e)),
                    &e,
                );
                status = 1;
                continue;
            }
        };
        // Target text for messages and the grant check on the final path.
        let tshown = if dest_is_dir {
            format!(
                "{}/{}",
                dest.trim_end_matches('/'),
                basename(s).unwrap_or_default()
            )
        } else {
            dest.clone()
        };
        let target: Target = match (dest_is_dir, basename(s)) {
            (true, Some(b)) => match dres.open_dir(&ctx.sh.grants) {
                Ok(d) => d.child(OsStr::new(&b)),
                Err(e) => {
                    ctx.fs_msg(dest, e);
                    status = 1;
                    continue;
                }
            },
            _ => dres.clone(),
        };
        if let Err(w) = ctx.sh.grants.check_dest(&target) {
            ctx.deny_msg(&tshown, w);
            status = 1;
            continue;
        }
        // Nothing is put in place of a path on the way to kapsel's key or
        // cache (it would decide what the next run finds there).
        if let Some(why) = ctx.sh.grants.holds(&target) {
            ctx.deny_msg(&tshown, why);
            status = 1;
            continue;
        }
        // The same file: the source with a final symlink followed (when
        // it leads inside the grants) is the target.
        let followed = if smd.is_symlink() {
            ctx.sh.grants.check_read(&ctx.sh.cwd, s).ok()
        } else {
            Some(sres.clone())
        };
        if followed.is_some_and(|f| f.same_file(&target)) {
            ctx.msg(&format!("'{s}' and '{tshown}' are the same file"));
            status = 1;
            continue;
        }
        if smd.is_dir() && target.path().starts_with(sres.path()) {
            ctx.msg(&format!(
                "cannot {} a directory, '{s}', into itself, '{tshown}'",
                if moving { "move" } else { "copy" }
            ));
            status = 1;
            continue;
        }
        if smd.is_dir() && !rec {
            ctx.msg(&format!("-r not specified; omitting directory '{s}'"));
            status = 1;
            continue;
        }
        if moving && smd.is_symlink() && sres.path().parent() != target.path().parent() {
            // Moving a link to another directory changes what a relative
            // target means there.
            ctx.deny_msg_text(
                s,
                crate::runerr::ErrorClass::Symlink,
                "refusing to copy a symlink",
            );
            status = 1;
            continue;
        }
        let g = ctx.sh.grants.clone();
        let r = if moving {
            match sres.rename_to(&target) {
                Ok(()) => Ok(()),
                Err(FsErr::Io(e)) if e.raw_os_error() == Some(18) => copy_tree(&g, &sres, &target)
                    .and_then(|_| {
                        if smd.is_dir() {
                            sres.remove_tree(&g, &ctx.sh.cwd)
                        } else {
                            sres.remove_file()
                        }
                        .map_err(|e| fse(sres.path(), e))
                    }),
                Err(e) => Err(fse(sres.path(), e)),
            }
        } else {
            copy_tree(&g, &sres, &target)
        };
        match r {
            Ok(()) => {
                if verbose {
                    ctx.puts(&format!("'{s}' -> '{tshown}'\n"));
                }
            }
            Err(CopyErr::Refused(line, class)) => {
                ctx.kapsel_line(&line, class);
                status = 1;
            }
            Err(CopyErr::Msg(m)) => {
                ctx.msg(&m);
                status = 1;
            }
            Err(CopyErr::Io(e)) => {
                let what = if moving {
                    "move"
                } else {
                    "create regular file"
                };
                if moving {
                    ctx.msg(&format!("cannot {what} '{s}' to '{tshown}': {}", e));
                } else {
                    ctx.msg(&format!("cannot {what} '{tshown}': {}", e));
                }
                status = 1;
            }
        }
    }
    status
}

// ---- ls -------------------------------------------------------------------

/// A user or group name from the host's own account files (not a run's
/// operand: these are read by name, as `ls` always has).
fn name_lookup(file: &str, id: u32) -> Option<String> {
    let s = std::fs::read_to_string(file).ok()?;
    for l in s.lines() {
        let f: Vec<&str> = l.split(':').collect();
        if f.len() > 2 && f[2].parse::<u32>().ok() == Some(id) {
            return Some(f[0].to_string());
        }
    }
    None
}

fn mode_string(md: &Meta) -> String {
    let m = md.mode();
    let t = md.type_char();
    let mut s = String::new();
    s.push(t);
    for (i, c) in "rwxrwxrwx".chars().enumerate() {
        s.push(if m & (1 << (8 - i)) != 0 { c } else { '-' });
    }
    s
}

struct Entry {
    name: String,
    target: Target,
    /// False for `..` of a directory at a grant's top: it lies outside the
    /// grants and is shown without being probed.
    probe: bool,
}

fn long_lines(g: &Grants, entries: &[Entry], with_total: bool) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut rows: Vec<(String, String, String, String, String, String, String)> = Vec::new();
    let mut blocks = 0u64;
    for e in entries {
        if !e.probe {
            let q = || "?".to_string();
            rows.push((
                "d?????????".into(),
                q(),
                q(),
                q(),
                q(),
                format!("{:>12}", "?"),
                e.name.clone(),
            ));
            continue;
        }
        let Ok(md) = e.target.lstat(g) else {
            continue;
        };
        blocks += md.blocks();
        let own = name_lookup("/etc/passwd", md.uid()).unwrap_or_else(|| md.uid().to_string());
        let grp = name_lookup("/etc/group", md.gid()).unwrap_or_else(|| md.gid().to_string());
        let mt = md.mtime();
        let date = if mt > now - 182 * 86400 - 43200 && mt <= now + 3600 {
            timefmt::format(mt, "%b %e %H:%M")
        } else {
            timefmt::format(mt, "%b %e  %Y")
        };
        let mut name = e.name.clone();
        if md.is_symlink()
            && let Some(t) = e.target.readlink()
        {
            name = format!("{name} -> {}", t.display());
        }
        rows.push((
            mode_string(&md),
            md.nlink().to_string(),
            own,
            grp,
            md.len().to_string(),
            date,
            name,
        ));
    }
    let w = |f: &dyn Fn(&LsRow) -> usize| rows.iter().map(f).max().unwrap_or(0);
    let (wl, wo, wg, ws) = (
        w(&|r| r.1.len()),
        w(&|r| r.2.len()),
        w(&|r| r.3.len()),
        w(&|r| r.4.len()),
    );
    let mut out = String::new();
    if with_total {
        out.push_str(&format!("total {}\n", blocks.div_ceil(2)));
    }
    for r in &rows {
        out.push_str(&format!(
            "{} {:>wl$} {:<wo$} {:<wg$} {:>ws$} {} {}\n",
            r.0, r.1, r.2, r.3, r.4, r.5, r.6
        ));
    }
    out
}

pub fn ls(ctx: &mut Ctx, a: &[String]) -> i32 {
    let spec = Spec {
        short: "1aAld",
        long: &[("all", 'a'), ("almost-all", 'A'), ("directory", 'd')],
        numeric: false,
        supported: "-1 -a -A -l -d",
    };
    let Ok(p) = getopt(ctx, a, &spec) else {
        return 2;
    };
    let (all, almost, long, dir_self) = (p.has('a'), p.has('A'), p.has('l'), p.has('d'));
    let ops = if p.operands.is_empty() {
        vec![".".to_string()]
    } else {
        p.operands.clone()
    };
    let mut status = 0;
    let mut files: Vec<Entry> = Vec::new();
    let mut dirs: Vec<(String, Target)> = Vec::new();
    for o in &ops {
        let Some(r) = ctx.rpath(o) else {
            status = 2;
            continue;
        };
        let md = match r.lstat(&ctx.sh.grants) {
            Ok(m) => m,
            Err(FsErr::Grant(w)) => {
                ctx.deny_msg(o, w);
                status = 2;
                continue;
            }
            Err(FsErr::Io(e)) => {
                ctx.io_fail(
                    o,
                    &format!("cannot access '{o}': {}", crate::shell::errstr(&e)),
                    &e,
                );
                status = 2;
                continue;
            }
        };
        if md.is_dir() && !dir_self {
            dirs.push((o.clone(), r));
        } else {
            // The entry itself, a final symlink not followed.
            let target = ctx
                .sh
                .grants
                .check_read_nofollow(&ctx.sh.cwd, o)
                .unwrap_or(r);
            files.push(Entry {
                name: o.clone(),
                target,
                probe: true,
            });
        }
    }
    files.sort_by(|x, y| x.name.cmp(&y.name));
    let mut first = true;
    if !files.is_empty() {
        let s = if long {
            long_lines(&ctx.sh.grants, &files, false)
        } else {
            files.iter().map(|e| format!("{}\n", e.name)).collect()
        };
        ctx.puts(&s);
        first = false;
    }
    let header = ops.len() > 1;
    for (name, r) in dirs {
        // A denied entry (kapsel's key or cache) does not exist here.
        let listed = r
            .open_dir(&ctx.sh.grants)
            .and_then(|d| d.list(&ctx.sh.grants).map(|names| (d, names)));
        let (d, raw) = match listed {
            Ok(v) => v,
            Err(FsErr::Grant(w)) => {
                ctx.deny_msg(&name, w);
                status = 2;
                continue;
            }
            Err(FsErr::Io(e)) => {
                ctx.io_fail(
                    &name,
                    &format!(
                        "cannot open directory '{name}': {}",
                        crate::shell::errstr(&e)
                    ),
                    &e,
                );
                status = 2;
                continue;
            }
        };
        let mut names: Vec<(String, OsString)> = raw
            .into_iter()
            .map(|n| (n.to_string_lossy().into_owned(), n))
            .collect();
        if !all && !almost {
            names.retain(|n| !n.0.starts_with('.'));
        }
        if all {
            names.push((".".into(), ".".into()));
            names.push(("..".into(), "..".into()));
        }
        names.sort();
        if header {
            let h = format!("{}{name}:\n", if first { "" } else { "\n" });
            ctx.puts(&h);
        }
        first = false;
        // `..` is probed only when the parent lies inside the grants.
        let up_ok = ctx
            .sh
            .grants
            .readable_path(d.path().parent().unwrap_or(d.path()));
        let entries: Vec<Entry> = names
            .iter()
            .map(|(shown, n)| Entry {
                name: shown.clone(),
                target: d.child(n),
                probe: n != ".." || up_ok,
            })
            .collect();
        let s = if long {
            long_lines(&ctx.sh.grants, &entries, true)
        } else {
            entries.iter().map(|e| format!("{}\n", e.name)).collect()
        };
        ctx.puts(&s);
    }
    status
}
