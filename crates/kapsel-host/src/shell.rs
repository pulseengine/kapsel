//! Session state, word expansion, redirects and built-in dispatch.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Cursor, Read, Write};
use std::path::PathBuf;
use std::rc::Rc;

use crate::HostError;
use crate::builtins;
use crate::grants::{self, GrantErr, Grants};
use crate::runerr::{ErrorClass, RunError, help_for};
use kapsel_plan::ParamOp;

/// A failed redirect: the class, the path concerned and the stderr line.
type RedirErr = (ErrorClass, Option<String>, String);

fn grant_class(w: GrantErr) -> ErrorClass {
    w.class()
}

/// A failed redirect open: a refusal found at use, or an I/O error.
fn fs_err(path: &str, e: grants::FsErr) -> (ErrorClass, Option<String>, String) {
    match e {
        grants::FsErr::Grant(w) => (
            grant_class(w),
            Some(path.to_string()),
            format!("kapsel: {path}: {}", w.reason()),
        ),
        grants::FsErr::Io(e) => (
            ErrorClass::of_io(&e),
            Some(path.to_string()),
            format!("kapsel: {path}: {}", errstr(&e)),
        ),
    }
}

pub type R<T> = Result<T, HostError>;

/// A cloneable, shared output stream (session stream, pipe or file).
#[derive(Clone)]
pub struct Sink(pub Rc<RefCell<dyn Write>>);

impl Sink {
    pub fn new<W: Write + 'static>(w: W) -> Self {
        Sink(Rc::new(RefCell::new(w)))
    }
    pub fn null() -> Self {
        Sink::new(io::sink())
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.borrow_mut().flush()
    }
}

/// An in-memory stream whose contents tests (and embedders) can read back.
#[derive(Clone, Default)]
pub struct SharedBuf(pub Rc<RefCell<Vec<u8>>>);

impl SharedBuf {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn contents(&self) -> Vec<u8> {
        self.0.borrow().clone()
    }
    pub fn string(&self) -> String {
        String::from_utf8_lossy(&self.0.borrow()).into_owned()
    }
    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }
}

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads from the session's shared stdin.
struct SharedRead(Rc<RefCell<Box<dyn Read>>>);
impl Read for SharedRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.borrow_mut().read(buf)
    }
}

/// Parts of a word as received from the compiled plan.
#[derive(Debug, Clone, PartialEq)]
pub enum WPart {
    Lit(String, bool),
    Var(String, bool),
    Glob(String),
    Captured(u32, bool),
}
pub type WWord = Vec<WPart>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ROp {
    Read,
    Write,
    Append,
    DupOut,
    DupIn,
    Heredoc,
}

#[derive(Debug, Clone)]
pub struct WRedirect {
    pub fd: u32,
    pub op: ROp,
    pub target: WWord,
    pub target_fd: u32,
}

pub fn lit(s: &str) -> WWord {
    vec![WPart::Lit(s.to_string(), true)]
}

struct Scope {
    vars: BTreeMap<String, String>,
    exported: BTreeSet<String>,
    cwd: PathBuf,
    status: i32,
}

pub struct Shell {
    pub grants: Grants,
    pub vars: BTreeMap<String, String>,
    pub exported: BTreeSet<String>,
    pub cwd: PathBuf,
    pub status: i32,
    pub stdin: Rc<RefCell<Box<dyn Read>>>,
    pub stdout: Sink,
    pub stderr: Sink,
    pipes: Vec<Rc<RefCell<Vec<u8>>>>,
    /// Pipes holding a parameter operator's or arithmetic result: their
    /// text is used as is, without the trailing-newline removal of `$(...)`.
    raw: BTreeSet<u32>,
    lists: Vec<Vec<String>>,
    scopes: Vec<Scope>,
    pub exit_request: Option<i32>,
    /// The command named by the last WIT `site` call (REQ-KS-060).
    pub site: Option<u32>,
    /// Errors the running call recorded; kept only if it fails.
    pub pending_errors: Vec<RunError>,
    /// The run errors of the current (or last) run, in order.
    pub run_errors: Vec<RunError>,
}

impl Shell {
    pub fn new(mut grants: Grants, cwd: PathBuf) -> Self {
        // The starting directory's identity, kept for the whole session:
        // `rm` never removes it, even after a move.
        grants.set_cwd(&cwd);
        Shell {
            grants,
            vars: BTreeMap::new(),
            exported: BTreeSet::new(),
            cwd,
            status: 0,
            stdin: Rc::new(RefCell::new(Box::new(io::empty()))),
            stdout: Sink::new(io::stdout()),
            stderr: Sink::new(io::stderr()),
            pipes: Vec::new(),
            raw: BTreeSet::new(),
            lists: Vec::new(),
            scopes: Vec::new(),
            exit_request: None,
            site: None,
            pending_errors: Vec::new(),
            run_errors: Vec::new(),
        }
    }

    /// Clears the per-run state (pipes, lists, open scopes).
    pub fn begin_run(&mut self) {
        self.pipes.clear();
        self.raw.clear();
        self.lists.clear();
        self.scopes.clear();
        self.exit_request = None;
        self.site = None;
        self.pending_errors.clear();
        self.run_errors.clear();
    }

    /// Drops the per-run tables once a run is over.
    pub fn end_run(&mut self) {
        self.pipes.clear();
        self.raw.clear();
        self.lists.clear();
        self.scopes.clear();
    }

    /// Subshell semantics: snapshot variables, exported names, cwd and `$?`.
    /// Pipes and lists are per run, so they survive a pop.
    pub fn scope_push(&mut self) {
        self.scopes.push(Scope {
            vars: self.vars.clone(),
            exported: self.exported.clone(),
            cwd: self.cwd.clone(),
            status: self.status,
        });
    }

    pub fn scope_pop(&mut self) -> R<()> {
        let s = self
            .scopes
            .pop()
            .ok_or_else(|| HostError("scope-pop without scope-push".into()))?;
        self.vars = s.vars;
        self.exported = s.exported;
        self.cwd = s.cwd;
        self.grants.set_cwd(&self.cwd);
        self.status = s.status;
        Ok(())
    }

    // ---- host imports -------------------------------------------------

    pub fn new_pipe(&mut self) -> u32 {
        self.pipes.push(Rc::new(RefCell::new(Vec::new())));
        self.pipes.len() as u32
    }

    pub fn pipe_write(&mut self, h: u32, bytes: &[u8]) {
        self.pipes[h as usize - 1]
            .borrow_mut()
            .extend_from_slice(bytes);
    }

    pub fn pipe_read(&self, h: u32) -> Vec<u8> {
        self.pipes[h as usize - 1].borrow().clone()
    }

    fn pipe(&self, h: u32) -> R<Rc<RefCell<Vec<u8>>>> {
        if h == 0 || h as usize > self.pipes.len() {
            return Err(HostError(format!("bad pipe handle {h}")));
        }
        Ok(self.pipes[h as usize - 1].clone())
    }

    pub fn set_var(&mut self, name: &str, value: &WWord) -> R<()> {
        let v = self.expand_nosplit(value)?;
        self.vars.insert(name.to_string(), v);
        Ok(())
    }

    pub fn expand_list(&mut self, words: &[WWord]) -> R<(u32, u32)> {
        let mut items = Vec::new();
        for w in words {
            items.extend(self.expand_fields(w)?);
        }
        let n = items.len() as u32;
        self.lists.push(items);
        Ok((self.lists.len() as u32, n))
    }

    pub fn bind_item(&mut self, name: &str, list: u32, index: u32) -> R<()> {
        let item = self
            .lists
            .get((list as usize).wrapping_sub(1))
            .and_then(|l| l.get(index as usize))
            .ok_or_else(|| HostError(format!("bad list item {list}[{index}]")))?
            .clone();
        self.vars.insert(name.to_string(), item);
        Ok(())
    }

    // ---- expansion -----------------------------------------------------

    pub fn var_value(&self, name: &str) -> String {
        if name == "?" {
            return self.status.to_string();
        }
        // kapsel passes no positional parameters to a script: there are
        // none, so `$#` is 0 (never empty: KS-R017 relies on that), and
        // `$@` and `$*` (joined by the first IFS character) are empty.
        if name == "#" {
            return "0".to_string();
        }
        if name == "@" || name == "*" {
            return String::new();
        }
        self.vars.get(name).cloned().unwrap_or_default()
    }

    fn captured(&self, h: u32) -> R<String> {
        let p = self.pipe(h)?;
        let s = String::from_utf8_lossy(&p.borrow()).into_owned();
        if self.raw.contains(&h) {
            return Ok(s);
        }
        Ok(s.trim_end_matches('\n').to_string())
    }

    fn part_value(&self, p: &WPart) -> R<Option<(String, bool)>> {
        Ok(match p {
            WPart::Var(n, q) => Some((self.var_value(n), *q)),
            WPart::Captured(h, q) => Some((self.captured(*h)?, *q)),
            _ => None,
        })
    }

    /// One `case` clause test (POSIX 2.9.4.3, 2.13): the subject and each
    /// pattern are expanded without field splitting or pathname expansion.
    /// In a pattern, unquoted text (glob parts, unquoted literals, the values
    /// of unquoted parameters and captures) is pattern text, in which a
    /// backslash makes the next character literal; quoted text matches
    /// itself. So a bracket expression split by quotes (`[a"-"c]`) keeps its
    /// quoted members literal.
    pub fn case_match(&self, subject: &WWord, patterns: &[WWord]) -> R<bool> {
        let s: Vec<char> = self.expand_nosplit(subject)?.chars().collect();
        for p in patterns {
            if fnmatch(&self.pattern(p)?, &s) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// A pattern word as (character, active) pairs: unquoted text (glob
    /// parts, unquoted literals, the values of unquoted parameters and
    /// captures) is pattern text, in which a backslash makes the next
    /// character literal; quoted text matches itself.
    fn pattern(&self, p: &WWord) -> R<Vec<(char, bool)>> {
        let mut pat: Vec<(char, bool)> = Vec::new();
        for part in p {
            match part {
                WPart::Lit(t, quoted) => pat.extend(t.chars().map(|c| (c, !quoted))),
                WPart::Glob(g) => pat.extend(g.chars().map(|c| (c, true))),
                other => {
                    let (val, quoted) = self.part_value(other)?.unwrap();
                    if quoted {
                        pat.extend(val.chars().map(|c| (c, false)));
                    } else {
                        let mut it = val.chars();
                        while let Some(c) = it.next() {
                            match (c, it.clone().next()) {
                                ('\\', Some(n)) => {
                                    it.next();
                                    pat.push((n, false));
                                }
                                _ => pat.push((c, true)),
                            }
                        }
                    }
                }
            }
        }
        Ok(pat)
    }

    /// Whether `name` is set: a variable that exists, or `$?` and `$#`.
    /// kapsel passes no positional parameters, so `$1`.. are unset.
    fn is_set(&self, name: &str) -> bool {
        matches!(name, "?" | "#") || self.vars.contains_key(name)
    }

    /// `${name<op>word}` and `${#name}` (POSIX 2.6.2). Returns a pipe whose
    /// text is the result, used as is; or `None` after `:?` / `?` wrote its
    /// message to stderr, when the plan must end with status 2.
    pub fn param(&mut self, name: &str, op: ParamOp, word: &WWord) -> R<Option<u32>> {
        let set = self.is_set(name);
        let value = self.var_value(name);
        let null = value.is_empty();
        let result = match op {
            ParamOp::Default | ParamOp::DefaultUnset => {
                let use_word = !set || (op == ParamOp::Default && null);
                if use_word {
                    self.expand_nosplit(word)?
                } else {
                    value
                }
            }
            ParamOp::Assign | ParamOp::AssignUnset => {
                if !set || (op == ParamOp::Assign && null) {
                    let w = self.expand_nosplit(word)?;
                    self.vars.insert(name.to_string(), w.clone());
                    w
                } else {
                    value
                }
            }
            ParamOp::Error | ParamOp::ErrorUnset => {
                if !set || (op == ParamOp::Error && null) {
                    let msg = self.expand_nosplit(word)?;
                    let msg = if !msg.is_empty() {
                        msg
                    } else if op == ParamOp::Error {
                        "parameter not set or null".to_string()
                    } else {
                        "parameter not set".to_string()
                    };
                    let mut err = self.stderr.clone();
                    err_line(&mut err, &format!("kapsel: {name}: {msg}"));
                    return Ok(None);
                }
                value
            }
            ParamOp::Alt | ParamOp::AltUnset => {
                if set && !(op == ParamOp::Alt && null) {
                    self.expand_nosplit(word)?
                } else {
                    String::new()
                }
            }
            ParamOp::Length => value.chars().count().to_string(),
            ParamOp::TrimSuffix
            | ParamOp::TrimSuffixLong
            | ParamOp::TrimPrefix
            | ParamOp::TrimPrefixLong => {
                let pat = self.pattern(word)?;
                let v: Vec<char> = value.chars().collect();
                match trim(&v, &pat, op) {
                    Some(t) => t,
                    None => {
                        let mut err = self.stderr.clone();
                        err_line(
                            &mut err,
                            &format!(
                                "kapsel: {name}: removing `{}` from a value of {} characters is \
                                 more matching work than kapsel allows; cut it with sed or cut",
                                op.text(),
                                v.len()
                            ),
                        );
                        return Ok(None);
                    }
                }
            }
        };
        Ok(Some(self.text_pipe(&result)))
    }

    /// `$name` read inside `$(( ))` (POSIX 2.6.4, as dash reads it): unset
    /// or empty is 0; otherwise an integer constant with optional sign and
    /// surrounding blanks. Anything else is reported and gives `None`.
    pub fn arith_get(&mut self, name: &str) -> Option<i64> {
        let value = self.var_value(name);
        match parse_arith_int(&value) {
            Ok(v) => Some(v),
            Err(e) => {
                let why = match e {
                    ArithValueError::NotANumber => "is not a number",
                    ArithValueError::OutOfRange => "is out of the signed 64-bit range",
                };
                let mut err = self.stderr.clone();
                err_line(
                    &mut err,
                    &format!("kapsel: arithmetic: `{name}` {why}: `{value}`"),
                );
                None
            }
        }
    }

    pub fn arith_set(&mut self, name: &str, value: i64) {
        self.vars.insert(name.to_string(), value.to_string());
    }

    /// Reports an arithmetic error: 0 division by zero, 1 a division that
    /// overflows, 2 a shift count outside 0..=63.
    pub fn arith_fail(&mut self, fault: u32) {
        let msg = match fault {
            0 => "division by zero",
            1 => "division overflows: the smallest value divided by -1",
            _ => "shift count must be between 0 and 63",
        };
        let mut err = self.stderr.clone();
        err_line(&mut err, &format!("kapsel: arithmetic: {msg}"));
    }

    /// A pipe holding `text`, used as is when expanded.
    pub fn text_pipe(&mut self, text: &str) -> u32 {
        let h = self.new_pipe();
        self.pipe_write(h, text.as_bytes());
        self.raw.insert(h);
        h
    }

    /// Concatenates the parts; no field splitting, no globbing.
    pub fn expand_nosplit(&self, w: &WWord) -> R<String> {
        let mut out = String::new();
        for p in w {
            match p {
                WPart::Lit(t, _) => out.push_str(t),
                WPart::Glob(g) => out.push_str(g),
                other => out.push_str(&self.part_value(other)?.unwrap().0),
            }
        }
        Ok(out)
    }

    /// Full expansion of one word into fields. Pathname expansion reads the
    /// word as `case_match` reads a pattern: unquoted text (glob parts,
    /// unquoted literals, the values of unquoted parameters and captures) is
    /// pattern text, in which a backslash from a value makes the next
    /// character literal; quoted text matches itself. So a bracket split by
    /// quotes, escapes or a variable (`[a"-"c]`, `[\*]`, `[$r]`) is still a
    /// bracket expression with literal quoted members. A field with no
    /// pattern element, or with no match, is used as written.
    pub fn expand_fields(&self, w: &WWord) -> R<Vec<String>> {
        let ifs = self
            .vars
            .get("IFS")
            .cloned()
            .unwrap_or_else(|| " \t\n".to_string());
        let mut fields: Vec<Vec<(char, bool)>> = Vec::new();
        let mut cur: Vec<(char, bool)> = Vec::new();
        let mut exists = false;
        for p in w {
            match p {
                WPart::Lit(t, q) => {
                    if *q || !t.is_empty() {
                        exists = true;
                    }
                    // An escape arrives as quoted text, so an unquoted
                    // literal's backslash is never an escape.
                    cur.extend(t.chars().map(|c| (c, !*q && c != '\\')));
                }
                WPart::Glob(g) => {
                    exists = true;
                    cur.extend(g.chars().map(|c| (c, true)));
                }
                // `"$@"` is one field per positional parameter: none.
                WPart::Var(n, true) if n == "@" => {}
                other => {
                    let (val, quoted) = self.part_value(other)?.unwrap();
                    if quoted {
                        exists = true;
                        cur.extend(val.chars().map(|c| (c, false)));
                    } else {
                        for c in val.chars() {
                            if ifs.contains(c) {
                                if c == ' ' || c == '\t' || c == '\n' {
                                    if exists {
                                        fields.push(std::mem::take(&mut cur));
                                        exists = false;
                                    }
                                } else {
                                    fields.push(std::mem::take(&mut cur));
                                    exists = false;
                                }
                            } else {
                                cur.push((c, true));
                                exists = true;
                            }
                        }
                    }
                }
            }
        }
        if exists {
            fields.push(cur);
        }
        let mut out = Vec::new();
        for f in fields {
            let written: String = f.iter().map(|(c, _)| *c).collect();
            let pat = unescape(&f);
            let m = if has_pattern(&pat) {
                self.glob_expand(&pat)
            } else {
                Vec::new()
            };
            if m.is_empty() {
                out.push(written);
            } else {
                out.extend(m);
            }
        }
        Ok(out)
    }

    fn glob_expand(&self, field: &[(char, bool)]) -> Vec<String> {
        let segs: Vec<&[(char, bool)]> = field.split(|(c, _)| *c == '/').collect();
        let mut cands: Vec<String> = vec![if field.first().map(|x| x.0) == Some('/') {
            "/".to_string()
        } else {
            String::new()
        }];
        let n = segs.len();
        for (i, seg) in segs.iter().enumerate() {
            let last = i + 1 == n;
            if seg.is_empty() {
                // leading slash (handled), double slash, or trailing slash
                if last && i > 0 {
                    cands.retain(|c| self.dir_ok(c));
                }
                continue;
            }
            let has_glob = has_pattern(seg);
            let mut next = Vec::new();
            for cand in &cands {
                if !has_glob {
                    let name: String = seg.iter().map(|x| x.0).collect();
                    let p = format!("{cand}{name}");
                    if last {
                        if self.exists_visible(&p) {
                            next.push(p);
                        }
                    } else {
                        next.push(format!("{p}/"));
                    }
                } else {
                    for name in self.list_dir(cand) {
                        if name.starts_with('.') && seg[0].0 != '.' {
                            continue;
                        }
                        let chars: Vec<char> = name.chars().collect();
                        if fnmatch(seg, &chars) {
                            let p = format!("{cand}{name}");
                            if last {
                                next.push(p);
                            } else if self.dir_ok(&p) {
                                next.push(format!("{p}/"));
                            }
                        }
                    }
                }
            }
            cands = next;
        }
        cands.sort();
        cands.dedup();
        cands.retain(|c| !c.is_empty());
        cands
    }

    /// A path outside every grant does not exist as far as globbing can tell:
    /// no stat runs on it. The entry itself is probed without following a
    /// final symlink.
    fn exists_visible(&self, p: &str) -> bool {
        match self.grants.check_read_nofollow(&self.cwd, p) {
            Ok(t) => t.lstat(&self.grants).is_ok(),
            Err(_) => false,
        }
    }

    fn dir_ok(&self, p: &str) -> bool {
        match self.grants.check_read(&self.cwd, p) {
            Ok(t) => t.lstat(&self.grants).is_ok_and(|m| m.is_dir()),
            Err(_) => false,
        }
    }

    fn list_dir(&self, cand: &str) -> Vec<String> {
        let arg = if cand.is_empty() { "." } else { cand };
        let Ok(resolved) = self.grants.check_read(&self.cwd, arg) else {
            return Vec::new();
        };
        // A denied entry (kapsel's key or cache) does not exist here.
        let mut v: Vec<String> = match resolved.list(&self.grants) {
            Ok(names) => names
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .collect(),
            Err(_) => Vec::new(),
        };
        v.sort();
        v
    }

    // ---- calls ---------------------------------------------------------

    /// Runs one built-in. Returns the status, or 256 + n for `exit n`.
    pub fn call(
        &mut self,
        argv: &[WWord],
        assigns: &[(String, WWord)],
        redirects: &[WRedirect],
        stdin: u32,
        stdout: u32,
    ) -> R<u32> {
        let mut args = Vec::new();
        for w in argv {
            args.extend(self.expand_fields(w)?);
        }
        if args.is_empty() {
            return Ok(0);
        }
        let mut avals = Vec::new();
        for (n, w) in assigns {
            avals.push((n.clone(), self.expand_nosplit(w)?));
        }
        let mut stdin_r: Box<dyn Read> = if stdin == 0 {
            Box::new(SharedRead(self.stdin.clone()))
        } else {
            let bytes = self.pipe(stdin)?.borrow().clone();
            Box::new(Cursor::new(bytes))
        };
        let mut out = if stdout == 0 {
            self.stdout.clone()
        } else {
            Sink(self.pipe(stdout)?)
        };
        let mut err = self.stderr.clone();
        self.pending_errors.clear();

        // Redirects, in order.
        let mut redirect_failed = false;
        for r in redirects {
            if let Err((class, operand, msg)) =
                self.apply_redirect(r, &mut stdin_r, &mut out, &mut err)
            {
                err_line(&mut err, &msg);
                let help = grants::reserved_help(&msg)
                    .or_else(|| grants::zwinger_help(self.grants.source, class, operand.as_deref()))
                    .unwrap_or_else(|| help_for(class, &args[0], operand.as_deref(), None));
                self.pending_errors.push(RunError {
                    site: self.site,
                    builtin: args[0].clone(),
                    class,
                    message: msg,
                    operand,
                    help,
                });
                redirect_failed = true;
                break;
            }
        }
        let status = if redirect_failed {
            1
        } else {
            // Temporary assignments, restored afterwards.
            let saved: Vec<(String, Option<String>)> = avals
                .iter()
                .map(|(n, _)| (n.clone(), self.vars.get(n).cloned()))
                .collect();
            for (n, v) in &avals {
                self.vars.insert(n.clone(), v.clone());
            }
            let st = builtins::run(self, &args, stdin_r, out.clone(), err.clone());
            for (n, old) in saved {
                match old {
                    Some(v) => self.vars.insert(n, v),
                    None => self.vars.remove(&n),
                };
            }
            st
        };
        let _ = out.flush();
        let _ = err.flush();
        // A run error counts only when the call failed (REQ-KS-060).
        let pending = std::mem::take(&mut self.pending_errors);
        if status != 0 && status < 256 {
            self.run_errors.extend(pending);
        }
        if status >= 256 {
            self.exit_request = Some(status - 256);
        }
        Ok(status as u32)
    }

    fn apply_redirect(
        &self,
        r: &WRedirect,
        stdin: &mut Box<dyn Read>,
        out: &mut Sink,
        err: &mut Sink,
    ) -> Result<(), RedirErr> {
        let other = |class: ErrorClass, m: String| (class, None, m);
        match r.op {
            ROp::Heredoc => {
                let body = self
                    .expand_nosplit(&r.target)
                    .map_err(|e| other(ErrorClass::Failed, e.0))?;
                *stdin = Box::new(Cursor::new(body.into_bytes()));
            }
            ROp::DupOut => match (r.fd, r.target_fd) {
                (1, 2) => *out = err.clone(),
                (2, 1) => *err = out.clone(),
                (a, b) if a == b => {}
                (a, b) => {
                    return Err(other(
                        ErrorClass::Usage,
                        format!("kapsel: {a}>&{b}: unsupported file descriptor"),
                    ));
                }
            },
            ROp::DupIn => {
                if r.fd != r.target_fd {
                    return Err(other(
                        ErrorClass::Usage,
                        format!(
                            "kapsel: {}<&{}: unsupported file descriptor",
                            r.fd, r.target_fd
                        ),
                    ));
                }
            }
            ROp::Read | ROp::Write | ROp::Append => {
                // As dash: a redirect target is neither field-split nor
                // pathname-expanded (`> *.txt` names the file `*.txt`).
                let path = &self
                    .expand_nosplit(&r.target)
                    .map_err(|e| other(ErrorClass::Failed, e.0))?;
                // An empty path names no file, never the current directory.
                if path.is_empty() {
                    return Err((
                        ErrorClass::NotFound,
                        Some(String::new()),
                        "kapsel: '': No such file or directory".to_string(),
                    ));
                }
                if r.op == ROp::Read {
                    if r.fd != 0 {
                        return Err(other(
                            ErrorClass::Usage,
                            format!("kapsel: {}<{path}: unsupported file descriptor", r.fd),
                        ));
                    }
                    if path == "/dev/null" {
                        *stdin = Box::new(io::empty());
                        return Ok(());
                    }
                    let resolved = self.grants.check_read(&self.cwd, path).map_err(|w| {
                        (
                            grant_class(w),
                            Some(path.clone()),
                            format!("kapsel: {path}: {}", w.reason()),
                        )
                    })?;
                    let f = resolved
                        .open_read(&self.grants)
                        .map_err(|e| fs_err(path, e))?;
                    *stdin = Box::new(f);
                } else {
                    if r.fd != 1 && r.fd != 2 {
                        return Err(other(
                            ErrorClass::Usage,
                            format!("kapsel: {}>{path}: unsupported file descriptor", r.fd),
                        ));
                    }
                    let sink = if path == "/dev/null" {
                        Sink::null()
                    } else {
                        let resolved =
                            self.grants
                                .check_write(&self.cwd, path, true)
                                .map_err(|w| {
                                    (
                                        grant_class(w),
                                        Some(path.clone()),
                                        format!("kapsel: {path}: {}", w.reason()),
                                    )
                                })?;
                        let mode = if r.op == ROp::Append {
                            grants::WMode::Append
                        } else {
                            grants::WMode::Truncate
                        };
                        let f = resolved
                            .open_write(&self.grants, mode)
                            .map_err(|e| fs_err(path, e))?;
                        Sink::new(f)
                    };
                    if r.fd == 1 {
                        *out = sink;
                    } else {
                        *err = sink;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Writes one diagnostic line (`name: operand: reason`, a grant refusal, a
/// failed redirect) to a built-in's stderr, with control characters escaped
/// as the rendered diagnostics escape them ([`kapsel_diag::escape_controls`]),
/// so an operand or path holding ESC cannot drive the terminal. Every
/// diagnostic line the host writes goes through here; data a built-in writes
/// (to stdout, or to stderr by redirection) never does.
pub fn err_line(err: &mut impl Write, line: &str) {
    let _ = writeln!(err, "{}", kapsel_diag::escape_controls(line));
}

/// `strerror`-style text for an io error, as GNU tools print it.
pub fn errstr(e: &io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// One element of a parsed pattern. Every element but `Star` matches exactly
/// one character.
#[derive(Debug)]
enum Tok {
    Char(char),
    Any,
    Star,
    /// A bracket expression: `neg` for `[!...]` / `[^...]`.
    Class {
        neg: bool,
        items: Vec<Item>,
    },
}

#[derive(Debug)]
enum Item {
    Char(char),
    Range(char, char),
    Named(String),
}

/// Parses (char, active) pattern elements; `active` marks pattern characters
/// (unquoted), the others match themselves. Inside a bracket expression the
/// closing `]`, a leading `!` or `^`, a range `-` and a `[:class:]` must be
/// active; an inactive character is a literal member. A `[` with no closing
/// `]` matches itself.
fn tokens(p: &[(char, bool)]) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            ('*', true) => out.push(Tok::Star),
            ('?', true) => out.push(Tok::Any),
            ('[', true) => {
                if let Some((tok, next)) = bracket(p, i) {
                    out.push(tok);
                    i = next;
                    continue;
                }
                out.push(Tok::Char('['));
            }
            (c, _) => out.push(Tok::Char(c)),
        }
        i += 1;
    }
    out
}

/// Whether the pattern holds anything but literal characters: an active
/// `*`, `?` or a closed bracket expression. A lone `[` is not a pattern. The
/// check stage decides with the same function whether a word may glob.
fn has_pattern(p: &[(char, bool)]) -> bool {
    kapsel_plan::sem::has_pattern(p)
}

/// What the matcher makes of the pattern: anything but literal characters.
/// `has_pattern` must agree (fnmatch_tests).
#[cfg(test)]
fn matcher_sees_pattern(p: &[(char, bool)]) -> bool {
    tokens(p).iter().any(|t| !matches!(t, Tok::Char(_)))
}

/// An active backslash (from an unquoted value) makes the next character a
/// literal, as in `case_match`'s patterns.
fn unescape(f: &[(char, bool)]) -> Vec<(char, bool)> {
    let mut out = Vec::with_capacity(f.len());
    let mut i = 0;
    while i < f.len() {
        match (f[i], f.get(i + 1)) {
            (('\\', true), Some(&(n, _))) => {
                out.push((n, false));
                i += 2;
            }
            (x, _) => {
                out.push(x);
                i += 1;
            }
        }
    }
    out
}

/// The bracket expression starting at `p[at]` (an active `[`), and the index
/// after its closing `]`; `None` when it is not closed.
fn bracket(p: &[(char, bool)], at: usize) -> Option<(Tok, usize)> {
    let mut i = at + 1;
    let neg = matches!(p.get(i), Some(&('!', true)) | Some(&('^', true)));
    if neg {
        i += 1;
    }
    let start = i;
    let class_end = |k: usize| -> Option<usize> {
        if p[k] == ('[', true) && p.get(k + 1).map(|x| x.0) == Some(':') {
            (k + 2..p.len().saturating_sub(1)).find(|&m| p[m].0 == ':' && p[m + 1].0 == ']')
        } else {
            None
        }
    };
    let mut j = start;
    let end = loop {
        if j >= p.len() {
            return None;
        }
        if let Some(close) = class_end(j) {
            j = close + 2;
            continue;
        }
        if p[j] == (']', true) && j > start {
            break j;
        }
        j += 1;
    };
    let mut items = Vec::new();
    let mut k = start;
    while k < end {
        if let Some(close) = class_end(k).filter(|&c| c < end) {
            items.push(Item::Named(p[k + 2..close].iter().map(|x| x.0).collect()));
            k = close + 2;
            continue;
        }
        if k + 2 < end && p[k + 1] == ('-', true) {
            items.push(Item::Range(p[k].0, p[k + 2].0));
            k += 3;
        } else {
            items.push(Item::Char(p[k].0));
            k += 1;
        }
    }
    Some((Tok::Class { neg, items }, end + 1))
}

fn one(t: &Tok, c: char) -> bool {
    match t {
        Tok::Char(x) => *x == c,
        Tok::Any => true,
        Tok::Star => false,
        Tok::Class { neg, items } => {
            let hit = items.iter().any(|it| match it {
                Item::Char(x) => *x == c,
                Item::Range(a, b) => *a <= c && c <= *b,
                Item::Named(n) => class_match(n, c),
            });
            hit != *neg
        }
    }
}

/// The most matching work one trim may do: the sum, over the split points
/// it tries, of (candidate length + 1) * (pattern length + 1).
pub const TRIM_BUDGET: u64 = 20_000_000;

/// Why a variable's value is not an integer for `$(( ))`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithValueError {
    /// Not a decimal, octal or hex constant.
    NotANumber,
    /// A constant outside the signed 64-bit range.
    OutOfRange,
}

/// A variable's value as `$(( ))` reads it (dash: strtoimax with base 0,
/// then nothing but blanks, through atomax): empty or blank is 0; otherwise
/// an optional sign and a decimal, octal (leading 0) or hex (0x) constant,
/// with leading and trailing white space (space, tab, newline, vertical
/// tab, form feed, carriage return) ignored. A magnitude outside the signed
/// 64-bit range is an error, as dash's "Illegal number"; only a constant
/// written in the expression saturates.
pub fn parse_arith_int(s: &str) -> Result<i64, ArithValueError> {
    use ArithValueError::*;
    let t = s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r'));
    if t.is_empty() {
        return Ok(0);
    }
    let (neg, body) = match t.as_bytes()[0] {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    let (radix, digits) = if let Some(h) = body.strip_prefix("0x").or(body.strip_prefix("0X")) {
        (16, h)
    } else if body.len() > 1 && body.starts_with('0') {
        (8, &body[1..])
    } else {
        (10, body)
    };
    if digits.is_empty() {
        return Err(NotANumber);
    }
    let mut mag: u128 = 0;
    for c in digits.chars() {
        let d = c.to_digit(radix).ok_or(NotANumber)?;
        // Capped above every in-range magnitude, so it cannot overflow.
        mag = (mag * radix as u128 + d as u128).min(1u128 << 64);
    }
    if neg {
        match mag {
            m if m <= i64::MAX as u128 => Ok(-(m as i64)),
            m if m == 1u128 << 63 => Ok(i64::MIN),
            _ => Err(OutOfRange),
        }
    } else if mag <= i64::MAX as u128 {
        Ok(mag as i64)
    } else {
        Err(OutOfRange)
    }
}

/// `${x%p}`, `${x%%p}`, `${x#p}`, `${x##p}`: the value with the shortest or
/// longest suffix or prefix that matches `pat` removed; the value unchanged
/// when none matches. One `fnmatch` per split point, each at most
/// len(candidate) * len(pattern) steps; `None` once the work would exceed
/// [`TRIM_BUDGET`], so a long value cannot hold the host for minutes.
fn trim(v: &[char], pat: &[(char, bool)], op: ParamOp) -> Option<String> {
    let n = v.len();
    let m = pat.len() as u64 + 1;
    let text = |r: std::ops::Range<usize>| v[r].iter().collect::<String>();
    let order: Box<dyn Iterator<Item = usize>> = match op {
        ParamOp::TrimPrefix | ParamOp::TrimSuffixLong => Box::new(0..=n),
        _ => Box::new((0..=n).rev()),
    };
    let prefix = matches!(op, ParamOp::TrimPrefix | ParamOp::TrimPrefixLong);
    let mut work = 0u64;
    for k in order {
        let cand = if prefix { &v[..k] } else { &v[k..] };
        work += (cand.len() as u64 + 1) * m;
        if work > TRIM_BUDGET {
            return None;
        }
        if fnmatch(pat, cand) {
            return Some(if prefix { text(k..n) } else { text(0..k) });
        }
    }
    Some(text(0..n))
}

/// fnmatch over (char, active) pattern elements; `active` marks pattern
/// characters. Iterative: every element but `*` matches one character, so on
/// a mismatch it is enough to retry from the last `*` one character further
/// on. Time is at most len(pattern) * len(subject), with no recursion.
pub fn fnmatch(p: &[(char, bool)], s: &[char]) -> bool {
    let toks = tokens(p);
    let (mut ti, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if let Some(t) = toks.get(ti) {
            if matches!(t, Tok::Star) {
                star = Some((ti, si));
                ti += 1;
                continue;
            }
            if one(t, s[si]) {
                ti += 1;
                si += 1;
                continue;
            }
        }
        match star {
            Some((st, ss)) => {
                star = Some((st, ss + 1));
                ti = st + 1;
                si = ss + 1;
            }
            None => return false,
        }
    }
    toks[ti.min(toks.len())..]
        .iter()
        .all(|t| matches!(t, Tok::Star))
}

pub fn class_match(name: &str, c: char) -> bool {
    match name {
        "alpha" => c.is_alphabetic(),
        "digit" => c.is_ascii_digit(),
        "alnum" => c.is_alphanumeric(),
        "upper" => c.is_uppercase(),
        "lower" => c.is_lowercase(),
        "space" => c.is_whitespace(),
        "blank" => c == ' ' || c == '\t',
        "punct" => c.is_ascii_punctuation(),
        "xdigit" => c.is_ascii_hexdigit(),
        "print" => !c.is_control(),
        "graph" => !c.is_control() && !c.is_whitespace(),
        "cntrl" => c.is_control(),
        _ => false,
    }
}

#[cfg(test)]
mod fnmatch_tests;
