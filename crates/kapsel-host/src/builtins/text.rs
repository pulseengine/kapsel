//! cat wc head tail grep

use super::regex_conv;
use super::{Ctx, Spec, getopt};
use std::ffi::OsString;
use std::path::PathBuf;

use crate::grants::{DirH, Target};
use crate::shell::fnmatch;

pub fn lines(data: &[u8]) -> Vec<&[u8]> {
    if data.is_empty() {
        return Vec::new();
    }
    let body = data.strip_suffix(b"\n").unwrap_or(data);
    body.split(|&b| b == b'\n').collect()
}

pub fn cat(ctx: &mut Ctx, a: &[String]) -> i32 {
    let spec = Spec {
        short: "nbsE",
        long: &[
            ("number", 'n'),
            ("number-nonblank", 'b'),
            ("squeeze-blank", 's'),
            ("show-ends", 'E'),
        ],
        numeric: false,
        supported: "-n -b -s -E",
    };
    let Ok(p) = getopt(ctx, a, &spec) else {
        return 2;
    };
    let (n, b, s, e) = (p.has('n'), p.has('b'), p.has('s'), p.has('E'));
    let plain = !(n || b || s || e);
    let files = if p.operands.is_empty() {
        vec!["-".to_string()]
    } else {
        p.operands.clone()
    };
    let mut status = 0;
    let mut num = 0u64;
    let mut prev_blank = false;
    for f in &files {
        let Some(data) = ctx.read_input(f) else {
            status = 1;
            continue;
        };
        if plain {
            ctx.put(&data);
            continue;
        }
        let ends_nl = data.ends_with(b"\n");
        let ls = lines(&data);
        let count = ls.len();
        for (i, l) in ls.iter().enumerate() {
            let blank = l.is_empty();
            if s && blank && prev_blank {
                continue;
            }
            prev_blank = blank;
            let mut o = Vec::new();
            if b {
                if !blank {
                    num += 1;
                    o.extend_from_slice(format!("{num:6}\t").as_bytes());
                }
            } else if n {
                num += 1;
                o.extend_from_slice(format!("{num:6}\t").as_bytes());
            }
            o.extend_from_slice(l);
            if e {
                o.push(b'$');
            }
            if i + 1 < count || ends_nl {
                o.push(b'\n');
            }
            ctx.put(&o);
        }
    }
    status
}

pub fn wc(ctx: &mut Ctx, a: &[String]) -> i32 {
    let spec = Spec {
        short: "lwcm",
        long: &[
            ("lines", 'l'),
            ("words", 'w'),
            ("bytes", 'c'),
            ("chars", 'm'),
        ],
        numeric: false,
        supported: "-l -w -c -m",
    };
    let Ok(p) = getopt(ctx, a, &spec) else {
        return 2;
    };
    let any = p.has('l') || p.has('w') || p.has('c') || p.has('m');
    let (l, w, c, m) = if any {
        (p.has('l'), p.has('w'), p.has('c'), p.has('m'))
    } else {
        (true, true, true, false)
    };
    let ncols = [l, w, c, m].iter().filter(|x| **x).count();
    let files = if p.operands.is_empty() {
        vec!["-".to_string()]
    } else {
        p.operands.clone()
    };
    let mut rows: Vec<(Vec<u64>, Option<String>)> = Vec::new();
    let mut status = 0;
    let mut total_bytes = 0u64;
    let mut stdin_used = false;
    for f in &files {
        let Some(data) = ctx.read_input(f) else {
            status = 1;
            continue;
        };
        if f == "-" {
            stdin_used = true;
        }
        total_bytes += data.len() as u64;
        let mut cols = Vec::new();
        if l {
            cols.push(data.iter().filter(|&&b| b == b'\n').count() as u64);
        }
        if w {
            let mut n = 0u64;
            let mut inw = false;
            for &b in &data {
                let sp = matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
                if !sp && !inw {
                    n += 1;
                }
                inw = !sp;
            }
            cols.push(n);
        }
        if m {
            cols.push(String::from_utf8_lossy(&data).chars().count() as u64);
        }
        if c {
            cols.push(data.len() as u64);
        }
        let name = if p.operands.is_empty() {
            None
        } else {
            Some(f.clone())
        };
        rows.push((cols, name));
    }
    let width = if ncols == 1 && files.len() <= 1 {
        1
    } else if stdin_used {
        7
    } else {
        total_bytes.to_string().len().max(1)
    };
    let mut total = vec![0u64; ncols];
    let emit = |ctx: &mut Ctx, cols: &[u64], name: Option<&str>| {
        let mut s = cols
            .iter()
            .map(|v| format!("{v:>width$}"))
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(n) = name {
            s.push(' ');
            s.push_str(n);
        }
        s.push('\n');
        ctx.puts(&s);
    };
    for (cols, name) in &rows {
        for (i, v) in cols.iter().enumerate() {
            total[i] += v;
        }
        emit(ctx, cols, name.as_deref());
    }
    if files.len() > 1 {
        emit(ctx, &total, Some("total"));
    }
    status
}

/// Parses a count like `5` or `+5` (tail). Returns (n, plus).
fn count_arg(
    ctx: &mut Ctx,
    v: &str,
    what: &str,
    allow_plus: bool,
    allow_minus: bool,
) -> Option<(i64, bool, bool)> {
    let (rest, plus, minus) = if let Some(r) = v.strip_prefix('+') {
        (r, true, false)
    } else if let Some(r) = v.strip_prefix('-') {
        (r, false, true)
    } else {
        (v, false, false)
    };
    let mut digits = rest.to_string();
    let mut mult = 1i64;
    if let Some(last) = digits.chars().last() {
        let m = match last {
            'k' | 'K' => Some(1024),
            'M' => Some(1024 * 1024),
            'b' => Some(512),
            _ => None,
        };
        if let Some(m) = m {
            mult = m;
            digits.pop();
        }
    }
    match digits.parse::<i64>() {
        Ok(n) if !(plus && !allow_plus) && !(minus && !allow_minus) => {
            Some((n * mult, plus, minus))
        }
        _ => {
            ctx.msg(&format!("invalid number of {what}: '{v}'"));
            None
        }
    }
}

pub fn head(ctx: &mut Ctx, a: &[String]) -> i32 {
    let spec = Spec {
        short: "n:c:qv",
        long: &[
            ("lines", 'n'),
            ("bytes", 'c'),
            ("quiet", 'q'),
            ("silent", 'q'),
            ("verbose", 'v'),
        ],
        numeric: true,
        supported: "-n N, -N, -c N, -q, -v",
    };
    let Ok(p) = getopt(ctx, a, &spec) else {
        return 2;
    };
    let bytes_mode = p.val('c').is_some()
        && p.flags.iter().rposition(|(f, _)| *f == 'c')
            > p.flags.iter().rposition(|(f, _)| *f == 'n');
    let (n, minus) = if bytes_mode {
        let Some((n, _, m)) = count_arg(ctx, p.val('c').unwrap(), "bytes", false, true) else {
            return 1;
        };
        (n, m)
    } else {
        match p.val('n') {
            Some(v) => {
                let Some((n, _, m)) = count_arg(ctx, v, "lines", false, true) else {
                    return 1;
                };
                (n, m)
            }
            None => (10, false),
        }
    };
    let files = if p.operands.is_empty() {
        vec!["-".to_string()]
    } else {
        p.operands.clone()
    };
    let header = (files.len() > 1 && !p.has('q')) || p.has('v');
    let mut status = 0;
    for (idx, f) in files.iter().enumerate() {
        let Some(data) = ctx.read_input(f) else {
            status = 1;
            continue;
        };
        if header {
            let name = if f == "-" { "standard input" } else { f };
            let h = format!("{}==> {} <==\n", if idx > 0 { "\n" } else { "" }, name);
            ctx.puts(&h);
        }
        if bytes_mode {
            let end = if minus {
                data.len().saturating_sub(n as usize)
            } else {
                (n as usize).min(data.len())
            };
            ctx.put(&data[..end]);
        } else {
            let mut ends = Vec::new();
            for (i, &b) in data.iter().enumerate() {
                if b == b'\n' {
                    ends.push(i + 1);
                }
            }
            let total_lines = ends.len()
                + if data.last().is_some_and(|&b| b != b'\n') {
                    1
                } else {
                    0
                };
            let keep = if minus {
                total_lines.saturating_sub(n as usize)
            } else {
                (n as usize).min(total_lines)
            };
            let end = if keep == 0 {
                0
            } else if keep <= ends.len() {
                ends[keep - 1]
            } else {
                data.len()
            };
            ctx.put(&data[..end]);
        }
    }
    status
}

pub fn tail(ctx: &mut Ctx, a: &[String]) -> i32 {
    let spec = Spec {
        short: "n:c:qv",
        long: &[
            ("lines", 'n'),
            ("bytes", 'c'),
            ("quiet", 'q'),
            ("silent", 'q'),
            ("verbose", 'v'),
        ],
        numeric: true,
        supported: "-n N, -n +N, -N, -c N, -q, -v",
    };
    let Ok(p) = getopt(ctx, a, &spec) else {
        return 2;
    };
    let bytes_mode = p.val('c').is_some()
        && p.flags.iter().rposition(|(f, _)| *f == 'c')
            > p.flags.iter().rposition(|(f, _)| *f == 'n');
    let (n, from_start) = if bytes_mode {
        let Some((n, plus, _)) = count_arg(ctx, p.val('c').unwrap(), "bytes", true, false) else {
            return 1;
        };
        (n, plus)
    } else {
        match p.val('n') {
            Some(v) => {
                // GNU accepts -n -5 as -n 5
                let v2 = v.strip_prefix('-').unwrap_or(v);
                let Some((n, plus, _)) = count_arg(ctx, v2, "lines", true, false) else {
                    return 1;
                };
                (n, plus)
            }
            None => (10, false),
        }
    };
    let files = if p.operands.is_empty() {
        vec!["-".to_string()]
    } else {
        p.operands.clone()
    };
    let header = (files.len() > 1 && !p.has('q')) || p.has('v');
    let mut status = 0;
    for (idx, f) in files.iter().enumerate() {
        let Some(data) = ctx.read_input(f) else {
            status = 1;
            continue;
        };
        if header {
            let name = if f == "-" { "standard input" } else { f };
            let h = format!("{}==> {} <==\n", if idx > 0 { "\n" } else { "" }, name);
            ctx.puts(&h);
        }
        if bytes_mode {
            let start = if from_start {
                (n as usize).saturating_sub(1).min(data.len())
            } else {
                data.len().saturating_sub(n as usize)
            };
            ctx.put(&data[start..]);
        } else {
            // start offsets of each line
            let mut starts = vec![0usize];
            for (i, &b) in data.iter().enumerate() {
                if b == b'\n' && i + 1 < data.len() {
                    starts.push(i + 1);
                }
            }
            if data.is_empty() {
                starts.clear();
            }
            let total = starts.len();
            let first = if from_start {
                (n as usize).saturating_sub(1)
            } else {
                total.saturating_sub(n as usize)
            };
            if first < total {
                ctx.put(&data[starts[first]..]);
            }
        }
    }
    status
}

// ---- grep ------------------------------------------------------------------

struct GrepOpts {
    re: regex::bytes::Regex,
    invert: bool,
    number: bool,
    only: bool,
    count: bool,
    list: bool,
    quiet: bool,
}

fn grep_data(ctx: &mut Ctx, o: &GrepOpts, name: Option<&str>, data: &[u8]) -> bool {
    let binary = data.contains(&0);
    let mut matched_lines = 0u64;
    let mut buf = Vec::new();
    let prefix = |n: usize, sep: char| -> Vec<u8> {
        let mut p = Vec::new();
        if let Some(nm) = name {
            p.extend_from_slice(nm.as_bytes());
            p.push(sep as u8);
        }
        if o.number {
            p.extend_from_slice(n.to_string().as_bytes());
            p.push(sep as u8);
        }
        p
    };
    for (i, l) in lines(data).iter().enumerate() {
        let is = o.re.is_match(l) != o.invert;
        if !is {
            continue;
        }
        matched_lines += 1;
        if o.quiet || o.list {
            break;
        }
        if o.count || binary {
            continue;
        }
        if o.only {
            if !o.invert {
                for m in o.re.find_iter(l) {
                    if m.as_bytes().is_empty() {
                        continue;
                    }
                    buf.extend_from_slice(&prefix(i + 1, ':'));
                    buf.extend_from_slice(m.as_bytes());
                    buf.push(b'\n');
                }
            }
        } else {
            buf.extend_from_slice(&prefix(i + 1, ':'));
            buf.extend_from_slice(l);
            buf.push(b'\n');
        }
    }
    if o.quiet {
        return matched_lines > 0;
    }
    if o.list {
        if matched_lines > 0 {
            let mut s = name.unwrap_or("(standard input)").as_bytes().to_vec();
            s.push(b'\n');
            ctx.put(&s);
        }
        return matched_lines > 0;
    }
    if o.count {
        let mut s = Vec::new();
        if let Some(nm) = name {
            s.extend_from_slice(nm.as_bytes());
            s.push(b':');
        }
        s.extend_from_slice(format!("{matched_lines}\n").as_bytes());
        ctx.put(&s);
    } else if binary && matched_lines > 0 {
        ctx.puts(&format!(
            "grep: {}: binary file matches\n",
            name.unwrap_or("(standard input)")
        ));
    } else {
        ctx.put(&buf);
    }
    matched_lines > 0
}

/// How the walk returns to a directory once a subdirectory is done.
enum Back {
    /// The subdirectory was entered from it: its verified `..`.
    Up,
    /// A followed symlink led elsewhere: reopened from `/` by verified
    /// identities.
    Reopen((PathBuf, Vec<(u64, u64)>)),
}

/// A directory on the walk's stack: its displayed name, the entries left,
/// its identity (for loop detection) and how to return from it.
struct Level {
    prefix: String,
    names: std::vec::IntoIter<OsString>,
    id: (u64, u64),
    back: Option<Back>,
}

fn sorted_names(ctx: &mut Ctx, dir: &str, d: &DirH) -> Option<Vec<OsString>> {
    // A denied entry (kapsel's key or cache) does not exist here.
    match d.list(&ctx.sh.grants) {
        Ok(mut names) => {
            names.sort_by_cached_key(|n| n.to_string_lossy().into_owned());
            Some(names)
        }
        Err(e) => {
            ctx.fs_msg(dir, e);
            None
        }
    }
}

/// grep's `--include=GLOB` and `--exclude-dir=GLOB` (REQ-KS-070), as GNU
/// grep has them: wildcard patterns (a backslash quotes the next character;
/// `*` matches `/` and a leading `.`). The walk matches an entry's base name;
/// a command-line operand matches when its whole name, or the part after any
/// `/`, does. A file is searched only when some `--include` matches it (all
/// files when there is none); a directory any `--exclude-dir` matches is
/// skipped before it is opened, so the patterns only ever narrow the walk.
#[derive(Default)]
struct Skip {
    include: Vec<Vec<(char, bool)>>,
    exclude_dir: Vec<Vec<(char, bool)>>,
}

impl Skip {
    fn glob(p: &str) -> Vec<(char, bool)> {
        let mut out = Vec::new();
        let mut it = p.chars();
        while let Some(c) = it.next() {
            match c {
                '\\' => out.push((it.next().unwrap_or('\\'), false)),
                c => out.push((c, true)),
            }
        }
        out
    }

    /// True when a pattern matches `name` (a base name) or, for a
    /// command-line name, any of its `/`-suffixes.
    fn matches(pats: &[Vec<(char, bool)>], name: &str, command_line: bool) -> bool {
        let chars: Vec<char> = name.chars().collect();
        let mut starts = vec![0];
        if command_line {
            for (i, w) in chars.windows(2).enumerate() {
                if w[0] == '/' && w[1] != '/' {
                    starts.push(i + 1);
                }
            }
        }
        starts
            .iter()
            .any(|&s| pats.iter().any(|p| fnmatch(p, &chars[s..])))
    }

    fn file(&self, name: &str, command_line: bool) -> bool {
        !self.include.is_empty() && !Self::matches(&self.include, name, command_line)
    }

    fn dir(&self, name: &str, command_line: bool) -> bool {
        Self::matches(&self.exclude_dir, name, command_line)
    }

    fn active(&self) -> bool {
        !self.include.is_empty() || !self.exclude_dir.is_empty()
    }
}

/// Calls `f` on every regular file under the checked directory `r` (named
/// `dir`, "" for the current directory of a bare `grep -r`), reached by
/// descriptor from it, one directory held open whatever the depth. With
/// `follow` (`-R`) a symlink is followed from the directory that holds it;
/// a directory already on the walk's stack is a loop, reported and
/// skipped. `skip` leaves out files by `--include` and directories by
/// `--exclude-dir`, matched on the entry's base name. Returns true when `f`
/// asked to stop.
fn walk(
    ctx: &mut Ctx,
    dir: &str,
    r: &Target,
    follow: bool,
    silent: bool,
    skip: &Skip,
    f: &mut dyn FnMut(&mut Ctx, &str, &Target) -> bool,
) -> bool {
    let mut cur = match r.open_dir(&ctx.sh.grants) {
        Ok(d) => d,
        Err(e) => {
            ctx.fs_msg(dir, e);
            return false;
        }
    };
    let Some(names) = sorted_names(ctx, dir, &cur) else {
        return false;
    };
    let mut stack = vec![Level {
        prefix: dir.to_string(),
        names: names.into_iter(),
        id: cur.id(),
        back: None,
    }];
    while let Some(top) = stack.last_mut() {
        let Some(n) = top.names.next() else {
            let done = stack.pop().expect("a level");
            let back = match done.back {
                None => Ok(()),
                Some(Back::Up) => cur.up(),
                Some(Back::Reopen(m)) => DirH::reopen(m).map(|d| cur = d),
            };
            if let Err(e) = back {
                ctx.fs_msg(&done.prefix, e);
                return false;
            }
            continue;
        };
        let child = if top.prefix.is_empty() {
            n.to_string_lossy().into_owned()
        } else {
            format!(
                "{}/{}",
                top.prefix.trim_end_matches('/'),
                n.to_string_lossy()
            )
        };
        let c = cur.child(&n);
        let Ok(md) = c.lstat(&ctx.sh.grants) else {
            continue;
        };
        let (md, c, linked) = if md.is_symlink() {
            if !follow {
                continue;
            }
            // Judged against the grants before anything is probed through
            // it, and resolved from the directory that holds it.
            let Ok(t) = ctx.sh.grants.check_read_in(&cur, &n) else {
                continue;
            };
            match t.lstat(&ctx.sh.grants) {
                Ok(m) => (m, t, true),
                Err(_) => continue,
            }
        } else {
            (md, c, false)
        };
        let base = n.to_string_lossy();
        if md.is_file() {
            if skip.file(&base, false) {
                continue;
            }
            if f(ctx, &child, &c) {
                return true;
            }
            continue;
        }
        if !md.is_dir() || skip.dir(&base, false) {
            continue;
        }
        if stack.iter().any(|l| l.id == md.id()) {
            if !silent {
                ctx.warn(&format!("{child}: warning: recursive directory loop"));
            }
            continue;
        }
        let back = if linked {
            let mark = cur.mark();
            match c.open_dir(&ctx.sh.grants) {
                Ok(d) => {
                    drop(c);
                    cur = d;
                }
                Err(e) => {
                    ctx.fs_msg(&child, e);
                    continue;
                }
            }
            Back::Reopen(mark)
        } else {
            drop(c);
            if let Err(e) = cur.down(&ctx.sh.grants, &n) {
                ctx.fs_msg(&child, e);
                continue;
            }
            Back::Up
        };
        let names = sorted_names(ctx, &child, &cur).unwrap_or_default();
        stack.push(Level {
            prefix: child,
            names: names.into_iter(),
            id: cur.id(),
            back: Some(back),
        });
    }
    false
}

/// getopt keys of grep's long-only options.
const INCLUDE: char = '\u{1}';
const EXCLUDE_DIR: char = '\u{2}';

pub fn grep(ctx: &mut Ctx, a: &[String]) -> i32 {
    let spec = Spec {
        // INCLUDE and EXCLUDE_DIR are long-only (keys outside [A-Za-z0-9]).
        short: "EFGnivrRlcoqhHswxe:\u{1}:\u{2}:",
        long: &[
            ("extended-regexp", 'E'),
            ("fixed-strings", 'F'),
            ("basic-regexp", 'G'),
            ("line-number", 'n'),
            ("ignore-case", 'i'),
            ("invert-match", 'v'),
            ("recursive", 'r'),
            ("dereference-recursive", 'R'),
            ("files-with-matches", 'l'),
            ("count", 'c'),
            ("only-matching", 'o'),
            ("quiet", 'q'),
            ("silent", 'q'),
            ("no-filename", 'h'),
            ("with-filename", 'H'),
            ("no-messages", 's'),
            ("word-regexp", 'w'),
            ("line-regexp", 'x'),
            ("regexp", 'e'),
            ("include", INCLUDE),
            ("exclude-dir", EXCLUDE_DIR),
        ],
        numeric: false,
        supported: "-E -F -G -n -i -v -r -R -l -c -o -q -h -H -s -w -x -e PATTERN \
                    --include=GLOB --exclude-dir=GLOB",
    };
    let Ok(p) = getopt(ctx, a, &spec) else {
        return 2;
    };
    let mut operands = p.operands.clone();
    let mut pats: Vec<String> = p.vals('e').iter().map(|s| s.to_string()).collect();
    if pats.is_empty() {
        if operands.is_empty() {
            ctx.msg("missing PATTERN; usage: grep [FLAGS] PATTERN [FILE...]");
            return 2;
        }
        pats.push(operands.remove(0));
    }
    let fixed = p.has('F');
    let ere = p.has('E');
    let mut alts = Vec::new();
    for pat in pats.iter().flat_map(|s| s.split('\n')) {
        let t = if fixed {
            Ok(regex::escape(pat))
        } else {
            regex_conv::translate_regex(pat, ere)
        };
        match t {
            Ok(t) => alts.push(format!("(?:{t})")),
            Err(e) => {
                ctx.regex_fail(pat, &format!("invalid regex '{pat}': {e}"), None);
                return 2;
            }
        }
    }
    let mut combined = alts.join("|");
    if p.has('x') {
        combined = format!("^(?:{combined})$");
    } else if p.has('w') {
        combined = format!("\\b(?:{combined})\\b");
    }
    let re = match regex_conv::build(&combined, p.has('i')) {
        Ok(r) => r,
        Err(e) => {
            let shown = if pats.len() == 1 {
                pats[0].clone()
            } else {
                pats.join("\\n")
            };
            // The first pattern that fails on its own, with the full error
            // (it marks the position).
            let full = pats.iter().find_map(|p| {
                let t = if fixed {
                    regex::escape(p)
                } else {
                    regex_conv::translate_regex(p, ere).ok()?
                };
                super::regex_error(&t)
            });
            ctx.regex_fail(
                &shown,
                &format!("invalid regex '{shown}': {e}"),
                full.as_deref(),
            );
            return 2;
        }
    };
    let o = GrepOpts {
        re,
        invert: p.has('v'),
        number: p.has('n'),
        only: p.has('o'),
        count: p.has('c'),
        list: p.has('l'),
        quiet: p.has('q'),
    };
    let recursive = p.has('r') || p.has('R');
    let follow = p.has('R');
    let silent = p.has('s');
    let skip = Skip {
        include: p.vals(INCLUDE).iter().map(|g| Skip::glob(g)).collect(),
        // GNU strips trailing slashes: `--exclude-dir=target/` is `target`.
        exclude_dir: p
            .vals(EXCLUDE_DIR)
            .iter()
            .map(|g| match g.trim_end_matches('/') {
                "" => Skip::glob(g),
                t => Skip::glob(t),
            })
            .collect(),
    };
    // An operand: a file to read (or `-`), or a directory to walk.
    enum Op {
        File(String),
        Dir(String, Target),
    }
    let mut ops: Vec<Op> = Vec::new();
    let mut status_err = false;
    if operands.is_empty() {
        if recursive {
            // `grep -r` with no file walks the current directory, named ""
            // here: an empty `dir` yields names without "./", as GNU does
            if let Some(r) = ctx.rpath(".") {
                ops.push(Op::Dir(String::new(), r));
            }
        } else {
            ops.push(Op::File("-".into()));
        }
    } else {
        for f in &operands {
            if recursive && f != "-" {
                let Some(r) = ctx.rpath(f) else {
                    status_err = true;
                    continue;
                };
                if r.lstat(&ctx.sh.grants).is_ok_and(|m| m.is_dir()) {
                    ops.push(Op::Dir(f.clone(), r));
                    continue;
                }
            }
            ops.push(Op::File(f.clone()));
        }
    }
    let show_names = if p.has('h') {
        false
    } else {
        p.has('H')
            || ops.len() > 1
            || (recursive && (operands.is_empty() || ops.iter().any(|o| matches!(o, Op::Dir(..)))))
    };
    let mut any = false;
    // Searches one file's data; true when `-q` has its answer.
    let mut search = |ctx: &mut Ctx, f: &str, data: Option<Vec<u8>>, err: &mut bool| -> bool {
        let Some(data) = data else {
            *err = true;
            return false;
        };
        let name = if show_names {
            Some(f)
        } else if o.list {
            Some(if f == "-" { "(standard input)" } else { f })
        } else {
            None
        };
        if grep_data(ctx, &o, name, &data) {
            any = true;
            return o.quiet;
        }
        false
    };
    for op in ops {
        match op {
            Op::Dir(name, r) => {
                // A directory operand is matched by its name (the bare `grep -r`
                // of the current directory, named "", never is).
                if !name.is_empty() && skip.dir(&name, true) {
                    continue;
                }
                let mut err = false;
                let stop = walk(ctx, &name, &r, follow, silent, &skip, &mut |ctx, f, t| {
                    let data = match t.read_all(&ctx.sh.grants) {
                        Ok(d) => Some(d),
                        Err(_) if silent => None,
                        Err(e) => {
                            ctx.fs_msg(f, e);
                            None
                        }
                    };
                    search(ctx, f, data, &mut err)
                });
                status_err |= err;
                if stop {
                    return 0;
                }
            }
            Op::File(f) => {
                if f != "-" && skip.active() {
                    // GNU opens the file first: a missing one is still an error.
                    let Some(r) = ctx.rpath(&f) else {
                        status_err = true;
                        continue;
                    };
                    match r.lstat(&ctx.sh.grants) {
                        Ok(m) if m.is_dir() && skip.dir(&f, true) => continue,
                        Ok(m) if !m.is_dir() && skip.file(&f, true) => continue,
                        Ok(_) => {}
                        Err(e) => {
                            if !silent {
                                ctx.fs_msg(&f, e);
                            }
                            status_err = true;
                            continue;
                        }
                    }
                }
                let data = if f == "-" {
                    Some(ctx.stdin_all())
                } else if silent {
                    let r = ctx.rpath(&f);
                    r.and_then(|r| r.read_all(&ctx.sh.grants).ok())
                } else {
                    ctx.read_input(&f)
                };
                if search(ctx, &f, data, &mut status_err) {
                    return 0;
                }
            }
        }
    }
    if status_err {
        2
    } else if any {
        0
    } else {
        1
    }
}
