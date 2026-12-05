//! The operand shapes KS-R001's status model reads (`crate::model`): what
//! the check can know before the run about the words of a simple command.
//! `test` / `[`, `exit`'s operand, `seq` and `sleep` are not re-implemented:
//! they go through `kapsel_plan::sem`, the code the host runs them with.
//!
//! Until v0.4.0 this module also combined these facts by hand into "this
//! right-hand side always ends with 0"; REQ-KS-029 moved that combination to
//! an SMT query over the per-built-in status model (`crate::decide`).

use kapsel_ast as ast;
use kapsel_plan::sem::{self, TestArg};

use crate::literal_of;

pub(crate) fn simple(c: &ast::Command) -> Option<&ast::SimpleCommand> {
    match c {
        ast::Command::Simple(s) => Some(s),
        _ => None,
    }
}

fn name_of(s: &ast::SimpleCommand) -> Option<String> {
    s.words.first().and_then(literal_of)
}

/// `true` or `:`, with any arguments.
pub(crate) fn is_true(s: &ast::SimpleCommand) -> Option<String> {
    name_of(s).filter(|n| n == "true" || n == ":")
}

/// A command whose status is 0 unless writing its output fails: enough for a
/// bare `exit` after it to count as exiting 0. `echo` with literal operands,
/// or `printf` with a literal format whose every directive is one that
/// takes any argument (`%s`, `%b`, `%c`, `%%`, with flags, a width and a
/// precision written as digits), and literal arguments; in both cases with
/// no redirect, since a redirect can fail (`echo hi > /etc/nope` is 1).
/// `printf "%d" x`, `printf "%q"` (1) and a bare `printf` (2) fail
/// True when `printf` with these literal operands certainly fails, as the
/// host's `printf` reads them: no format (status 2), a format that starts
/// with `-` (2), or a directive it does not know (`%q`, a `%` with no
/// conversion: 1) that the first pass over the format reaches. `\c` in the
/// format, and `%b` (whose argument may hold `\c`), can stop the output
/// before it, so nothing after them is claimed. A number that does not
/// parse (`printf %d x`) is not modelled here.
pub(crate) fn printf_always_fails(ops: &[String]) -> bool {
    let ops = match ops.first().map(String::as_str) {
        Some("--") => &ops[1..],
        _ => ops,
    };
    let Some(f) = ops.first() else {
        return true;
    };
    if f.starts_with('-') && f.len() > 1 {
        return true;
    }
    let c: Vec<char> = f.chars().collect();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '\\' if c.get(i + 1) == Some(&'c') => return false,
            '\\' => i += 2,
            '%' => {
                i += 1;
                while i < c.len() && matches!(c[i], '-' | '+' | ' ' | '0' | '#') {
                    i += 1;
                }
                if c.get(i) == Some(&'*') {
                    i += 1;
                } else {
                    while i < c.len() && c[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if c.get(i) == Some(&'.') {
                    i += 1;
                    if c.get(i) == Some(&'*') {
                        i += 1;
                    } else {
                        while i < c.len() && c[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
                while i < c.len() && matches!(c[i], 'l' | 'h' | 'L' | 'q' | 'j' | 'z' | 't') {
                    i += 1;
                }
                match c.get(i) {
                    Some('b') => return false,
                    Some(
                        '%' | 's' | 'c' | 'd' | 'i' | 'u' | 'o' | 'x' | 'X' | 'f' | 'F' | 'e' | 'E'
                        | 'g' | 'G',
                    ) => i += 1,
                    _ => return true,
                }
            }
            _ => i += 1,
        }
    }
    false
}

/// True when every `%` directive of a `printf` format is one the host's
/// `printf` accepts with any argument (or none): flags `-+ 0#`, a width and
/// a precision of digits only (`*` reads an argument as a number), length
/// letters, and the conversion `s`, `b`, `c` or `%`. Backslash escapes in
/// the format never fail (`\c` stops the output, status 0).
/// True when a word holds a command substitution anywhere.
fn has_subst(parts: &[ast::WordPart]) -> bool {
    parts.iter().any(|p| match p {
        ast::WordPart::CommandSubst { .. } => true,
        ast::WordPart::DoubleQuoted { parts } => has_subst(parts),
        _ => false,
    })
}

/// A redirect that cannot fail in the host: duplicating fd 1 onto 2 or 2
/// onto 1 (or a fd onto itself), a heredoc whose body has no command
/// substitution, and `/dev/null`, which the host opens without a grant.
fn quiet_redirect(r: &ast::Redirect) -> bool {
    use ast::{RedirectOp as O, RedirectTarget as T};
    match (r.op, &r.target) {
        (O::DupOut, T::Fd { fd }) => {
            let from = r.fd.unwrap_or(1);
            from == *fd || matches!((from, *fd), (1, 2) | (2, 1))
        }
        (O::DupIn, T::Fd { fd }) => r.fd.unwrap_or(0) == *fd,
        (O::Heredoc, T::Heredoc { body, .. }) => !has_subst(&body.parts),
        (O::Write | O::Append, T::Word { word }) => {
            matches!(r.fd.unwrap_or(1), 1 | 2) && literal_of(word).as_deref() == Some("/dev/null")
        }
        (O::Read, T::Word { word }) => {
            r.fd.unwrap_or(0) == 0 && literal_of(word).as_deref() == Some("/dev/null")
        }
        _ => false,
    }
}

/// True when the command's standard output ends up on `/dev/null`, which
/// the host opens as `Sink::null()` (a write there never fails): the last
/// redirect of fd 1 is `> /dev/null` or `>> /dev/null`, and no later `>&2`
/// moves it.
pub(crate) fn stdout_null(s: &ast::SimpleCommand) -> bool {
    use ast::{RedirectOp as O, RedirectTarget as T};
    let mut null = false;
    for r in &s.redirects {
        match (r.op, &r.target) {
            (O::Write | O::Append, T::Word { word }) if r.fd.unwrap_or(1) == 1 => {
                null = literal_of(word).as_deref() == Some("/dev/null");
            }
            (O::DupOut, T::Fd { fd }) if r.fd.unwrap_or(1) == 1 && *fd != 1 => null = false,
            _ => {}
        }
    }
    null
}

/// `echo -n` with no other operand: it writes no byte, and the host fails
/// a built-in only on an actual write or flush error (`builtins::run`).
pub(crate) fn echo_writes_nothing(s: &ast::SimpleCommand) -> bool {
    literal_words(s).is_some_and(|w| w == ["-n"])
}

/// `printf` with literal operands whose only way to fail is a write: a
/// format (after an optional `--`) whose directives are `%s`, `%b`, `%c` or
/// `%%`, with flags, a width and a precision written as digits. Returns
/// Some(true) when it also writes no byte: an empty format, or one made of
/// `%s` / `%b` only, with no operand after it.
pub(crate) fn printf_only_write_fails(s: &ast::SimpleCommand) -> Option<bool> {
    let words = literal_words(s)?;
    let ops = match words.first().map(String::as_str) {
        Some("--") => &words[1..],
        _ => &words[..],
    };
    let f = ops.first()?;
    if (f.starts_with('-') && f.len() > 1) || !printf_format_ok(f) {
        return None;
    }
    let only_strings = f
        .split("%s")
        .flat_map(|x| x.split("%b"))
        .all(|x| x.is_empty());
    Some(ops.len() == 1 && only_strings)
}

/// True when every `%` directive of a `printf` format is one the host's
/// `printf` accepts with any argument (or none): flags `-+ 0#`, a width and
/// a precision of digits only, length letters, and the conversion `s`, `b`,
/// `c` or `%`. Backslash escapes in the format never fail.
fn printf_format_ok(f: &str) -> bool {
    let c: Vec<char> = f.chars().collect();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            // An escape's character is never a directive (`\%`).
            '\\' => i += 2,
            '%' => {
                i += 1;
                while i < c.len() && matches!(c[i], '-' | '+' | ' ' | '0' | '#') {
                    i += 1;
                }
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
                if c.get(i) == Some(&'.') {
                    i += 1;
                    while i < c.len() && c[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                while i < c.len() && matches!(c[i], 'l' | 'h' | 'L' | 'q' | 'j' | 'z' | 't') {
                    i += 1;
                }
                if !matches!(c.get(i), Some('s' | 'b' | 'c' | '%')) {
                    return false;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    true
}

pub(crate) fn quiet(s: &ast::SimpleCommand) -> bool {
    s.redirects.iter().all(quiet_redirect)
}

/// True when a command substitution's body writes nothing to standard output
/// by definition: only `true`, `:`, `false`, `exit`, `test`, `[`, `export`
/// with operands (not the listing form), and assignments, with no redirects.
/// `$(false)` expands to nothing.
fn silent(script: &ast::Script) -> bool {
    script.items.iter().all(|i| {
        std::iter::once(&i.first)
            .chain(i.rest.iter().map(|(_, p)| p))
            .all(|p| {
                p.commands.iter().all(|c| match c {
                    ast::Command::Simple(s) if s.redirects.is_empty() => {
                        match name_of(s).as_deref() {
                            None => s.words.is_empty(),
                            Some("true" | ":" | "false" | "exit" | "test" | "[") => true,
                            Some("export") => {
                                matches!(export_model(s), Some(Export::Zero | Export::Fails))
                            }
                            Some(_) => false,
                        }
                    }
                    _ => false,
                })
            })
    })
}

// ---- words -------------------------------------------------------------------

/// A value only the run knows inside a word: a parameter (the same name
/// twice is the same value) or a command substitution (each its own).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Slot {
    Param(String),
    Subst(usize),
}

#[derive(Debug, Clone)]
enum Seg {
    Lit(String),
    Slot(Slot),
}

/// A word as known text and values only the run knows. None when the word
/// has an unquoted expansion or glob that can split into several fields or
/// none (an unquoted substitution of a command that prints nothing expands
/// to nothing and is dropped).
pub(crate) struct Shape {
    segs: Vec<Seg>,
    /// Any quoted part: the word is one field even if its value is empty.
    quoted: bool,
    /// No command substitution among the slots, so two expansions of the
    /// same word give the same value.
    pure: bool,
}

impl Shape {
    fn has_slots(&self) -> bool {
        self.segs.iter().any(|s| matches!(s, Seg::Slot(_)))
    }
    /// The known text before the first slot.
    fn lead(&self) -> String {
        let mut out = String::new();
        for s in &self.segs {
            match s {
                Seg::Lit(t) => out.push_str(t),
                Seg::Slot(_) => break,
            }
        }
        out
    }
    /// All known text.
    fn known(&self) -> String {
        self.segs
            .iter()
            .filter_map(|s| match s {
                Seg::Lit(t) => Some(t.as_str()),
                Seg::Slot(_) => None,
            })
            .collect()
    }
    /// The value when it has no slot.
    fn value(&self) -> Option<String> {
        (!self.has_slots()).then(|| self.known())
    }
    /// True when no field comes of it (an unquoted `$(false)`).
    fn vanishes(&self) -> bool {
        !self.has_slots() && !self.quoted && self.known().is_empty()
    }
}

pub(crate) fn shape(w: &ast::Word) -> Option<Shape> {
    let mut sh = Shape {
        segs: Vec::new(),
        quoted: false,
        pure: true,
    };
    for part in &w.parts {
        match part {
            ast::WordPart::Literal { text } => sh.segs.push(Seg::Lit(text.clone())),
            ast::WordPart::SingleQuoted { text } => {
                sh.quoted = true;
                sh.segs.push(Seg::Lit(text.clone()));
            }
            ast::WordPart::DoubleQuoted { parts } => {
                sh.quoted = true;
                for q in parts {
                    match q {
                        ast::WordPart::Literal { text } => sh.segs.push(Seg::Lit(text.clone())),
                        ast::WordPart::CommandSubst { script } if silent(script) => {}
                        ast::WordPart::CommandSubst { script } => {
                            sh.pure = false;
                            let id = &**script as *const ast::Script as usize;
                            sh.segs.push(Seg::Slot(Slot::Subst(id)));
                        }
                        // `"$@"` is one field per positional parameter (zero
                        // or more), not one word: its shape is the run's.
                        ast::WordPart::Param { name } if name == "@" => {
                            #[cfg(test)]
                            if crate::model::planted() == crate::model::Plant::DollarAtOneField {
                                sh.segs.push(Seg::Slot(Slot::Param(name.clone())));
                                continue;
                            }
                            return None;
                        }
                        ast::WordPart::Param { name } => {
                            sh.segs.push(Seg::Slot(Slot::Param(name.clone())))
                        }
                        _ => return None,
                    }
                }
            }
            ast::WordPart::CommandSubst { script } if silent(script) => {}
            _ => return None,
        }
    }
    Some(sh)
}

/// The known text before the first value only the run knows, whether the
/// word has such a value, and the whole known text.
struct Pieces {
    lead: String,
    known: String,
    quoted: bool,
    unknown: bool,
}

fn pieces(w: &ast::Word) -> Option<Pieces> {
    let sh = shape(w)?;
    Some(Pieces {
        lead: sh.lead(),
        known: sh.known(),
        quoted: sh.quoted,
        unknown: sh.has_slots(),
    })
}

/// True when some values of the slots make the word exactly `s`.
fn can_equal(segs: &[Seg], s: &str, binds: &mut Vec<(Slot, String)>) -> bool {
    let Some((first, rest)) = segs.split_first() else {
        return s.is_empty();
    };
    match first {
        Seg::Lit(t) => s
            .strip_prefix(t.as_str())
            .is_some_and(|r| can_equal(rest, r, binds)),
        Seg::Slot(k) => {
            if let Some(v) = binds.iter().find(|(b, _)| b == k).map(|(_, v)| v.clone()) {
                return s
                    .strip_prefix(v.as_str())
                    .is_some_and(|r| can_equal(rest, r, binds));
            }
            for i in (0..=s.len()).filter(|&i| s.is_char_boundary(i)) {
                binds.push((k.clone(), s[..i].to_string()));
                let ok = can_equal(rest, &s[i..], binds);
                binds.pop();
                if ok {
                    return true;
                }
            }
            false
        }
    }
}

/// The kinds a value with slots can take, as far as `test` can tell them
/// apart: each word it treats as an operator (and `]`) that the value can
/// equal, the empty string, a `-` word that is no operator (two characters,
/// or another length), and any other non-empty word.
#[derive(Debug, Clone)]
enum Form {
    Known(String),
    Word(String),
    Dash(bool, String),
}

fn forms(sh: &Shape) -> Vec<Form> {
    let lead = sh.lead();
    let mut v = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for cand in sem::TEST_UNARY
        .iter()
        .chain(sem::TEST_BINARY)
        .chain(sem::TEST_OTHER)
        .chain(&["]"])
    {
        if !seen.contains(cand) && can_equal(&sh.segs, cand, &mut Vec::new()) {
            v.push(Form::Known(cand.to_string()));
        }
        seen.push(cand);
    }
    let min_len = sh.known().chars().count();
    if min_len == 0 {
        v.push(Form::Known(String::new()));
    }
    let dash = lead.is_empty() || lead.starts_with('-');
    if dash && min_len <= 2 {
        v.push(Form::Dash(true, lead.clone()));
    }
    if dash {
        v.push(Form::Dash(false, lead.clone()));
    }
    if !lead.starts_with('-') {
        v.push(Form::Word(lead));
    }
    v
}

/// What is known before the run about a `test` / `[` command's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TestFold {
    True,
    False,
    Malformed,
    /// False or malformed, depending on the expansions.
    Fails,
}

/// One argument of the test: no field, a known value, or one dimension of
/// the forms to try.
enum Choice {
    Vanish,
    Fixed(String),
    Dim(usize),
}

/// At most this many combinations of forms are tried.
const MAX_COMBOS: usize = 1 << 16;

/// The status of a `test` / `[` command when it is known before the run:
/// the shared evaluator, run once for every combination of the forms each
/// expansion can take. The same word twice (no command substitution in it)
/// takes the same form and value in both places.
pub(crate) fn test_status(s: &ast::SimpleCommand) -> Option<TestFold> {
    let bracket = match name_of(s)?.as_str() {
        "test" => false,
        "[" => true,
        _ => return None,
    };
    let mut dims: Vec<(Vec<Form>, Option<u32>)> = Vec::new();
    let mut groups: Vec<(&ast::Word, usize)> = Vec::new();
    let mut choices = Vec::new();
    for w in &s.words[1..] {
        let sh = shape(w)?;
        if !sh.has_slots() {
            choices.push(if sh.vanishes() {
                Choice::Vanish
            } else {
                Choice::Fixed(sh.known())
            });
            continue;
        }
        if sh.pure
            && let Some(&(_, d)) = groups.iter().find(|(g, _)| g.parts == w.parts)
        {
            choices.push(Choice::Dim(d));
            continue;
        }
        let d = dims.len();
        let id = sh.pure.then_some(d as u32);
        dims.push((forms(&sh), id));
        if sh.pure {
            groups.push((w, d));
        }
        choices.push(Choice::Dim(d));
    }
    // A checked product, so a long list of expansions cannot overflow past
    // the cap.
    let combos = dims.iter().try_fold(1usize, |a, (f, _)| {
        a.checked_mul(f.len()).filter(|&n| n <= MAX_COMBOS)
    })?;
    let (mut zero, mut one, mut two) = (false, false, false);
    for mut i in 0..combos {
        let pick: Vec<usize> = dims
            .iter()
            .map(|(f, _)| {
                let k = i % f.len();
                i /= f.len();
                k
            })
            .collect();
        let args: Vec<TestArg> = choices
            .iter()
            .filter_map(|c| match c {
                Choice::Vanish => None,
                Choice::Fixed(v) => Some(TestArg::Known(v)),
                Choice::Dim(d) => {
                    let (f, id) = &dims[*d];
                    Some(match &f[pick[*d]] {
                        Form::Known(v) => TestArg::Known(v),
                        Form::Word(lead) => TestArg::Word { lead, id: *id },
                        Form::Dash(short, lead) => TestArg::Dash {
                            short: *short,
                            lead,
                            id: *id,
                        },
                    })
                }
            })
            .collect();
        // File tests (`-e`, `-f`, ...) on a non-empty path are answered by
        // the run.
        match sem::eval_test(&args, bracket, &mut |_, _| None).status()? {
            0 => zero = true,
            1 => one = true,
            _ => two = true,
        }
    }
    Some(match (zero, one, two) {
        (true, false, false) => TestFold::True,
        (false, true, false) => TestFold::False,
        (false, false, true) => TestFold::Malformed,
        (false, true, true) => TestFold::Fails,
        _ => return None,
    })
}

// ---- built-ins ---------------------------------------------------------------

/// What is known about the status of an `export` command, parsed the way
/// the host parses it (GNU options: `-p` anywhere, `--` ends the options).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Export {
    /// Operands that are all valid names: status 0.
    Zero,
    /// An operand that is not a valid name, or a flag the host rejects.
    Fails,
    /// No operand: it lists the exported variables, and fails when writing
    /// them fails.
    List,
}

/// The name part of an operand (before `=`).
fn export_name(v: &str) -> &str {
    v.split_once('=').map_or(v, |(n, _)| n)
}

/// True when a name starting with `lead` (and continuing with anything) is
/// certainly not valid.
fn invalid_name_lead(lead: &str) -> bool {
    match lead.split_once('=') {
        Some((n, _)) => !sem::valid_name(n),
        None => {
            !lead.is_empty()
                && !lead.chars().enumerate().all(|(i, c)| {
                    c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
                })
        }
    }
}

pub(crate) fn export_model(s: &ast::SimpleCommand) -> Option<Export> {
    let (name, ops) = s.words.split_first()?;
    if literal_of(name).as_deref() != Some("export") {
        return None;
    }
    let words: Vec<Option<Pieces>> = ops.iter().map(pieces).collect();
    // A word that fails whether it is read as an operand or as a flag.
    let always_fails = |p: &Pieces| {
        if !p.unknown {
            let v = &p.known;
            if let Some(flags) = v.strip_prefix('-') {
                v != "--" && !(!flags.is_empty() && flags.chars().all(|c| c == 'p'))
            } else {
                !sem::valid_name(export_name(v))
            }
        } else {
            !p.lead.starts_with('-') && !p.lead.is_empty() && invalid_name_lead(&p.lead)
        }
    };
    if words.iter().flatten().any(always_fails) {
        return Some(Export::Fails);
    }
    let mut only_operands = false;
    let mut operands = 0;
    let mut unknown = false;
    for p in &words {
        let p = p.as_ref()?;
        if p.unknown {
            // A value only the run knows: an operand when it cannot start
            // with `-`.
            if p.lead.is_empty() || p.lead.starts_with('-') {
                if !only_operands {
                    return None;
                }
                unknown = true;
            } else if !p.lead.contains('=') {
                unknown = true;
            }
            operands += 1;
            continue;
        }
        let v = p.known.as_str();
        if only_operands || v == "-" || !v.starts_with('-') {
            if !sem::valid_name(export_name(v)) {
                return Some(Export::Fails);
            }
            operands += 1;
        } else if v == "--" {
            only_operands = true;
        }
        // Otherwise `-p`, `-pp`: always_fails passed it.
    }
    if operands == 0 {
        Some(Export::List)
    } else if unknown {
        None
    } else {
        Some(Export::Zero)
    }
}

/// The arguments of a command when every word is literal.
pub(crate) fn literal_words(s: &ast::SimpleCommand) -> Option<Vec<String>> {
    s.words[1..].iter().map(literal_of).collect()
}

/// The literal operands of `sleep` as the host's option parser leaves them:
/// `Err(())` when a word before `--` is read as a flag (usage error, status
/// 2). `None` when a word is not literal.
fn sleep_operands(s: &ast::SimpleCommand) -> Option<Result<Vec<String>, ()>> {
    let words: Vec<String> = s.words[1..].iter().map(literal_of).collect::<Option<_>>()?;
    let mut ops = Vec::new();
    let mut only = false;
    for w in words {
        if only || w == "-" || !w.starts_with('-') {
            ops.push(w);
        } else if w == "--" {
            only = true;
        } else {
            return Some(Err(()));
        }
    }
    Some(Ok(ops))
}

/// `sleep` with literal durations it accepts, or `seq` with literal operands
/// whose range is empty: no output, status 0.
pub(crate) fn builtin_zero(s: &ast::SimpleCommand) -> bool {
    let zero = || match name_of(s)?.as_str() {
        "sleep" => {
            let ops = sleep_operands(s)?.ok()?;
            let refs: Vec<&str> = ops.iter().map(String::as_str).collect();
            Some(sem::sleep_seconds(&refs).is_ok())
        }
        "seq" => {
            let words = literal_words(s)?;
            let refs: Vec<&str> = words.iter().map(String::as_str).collect();
            // Flags as the host's `seq` reads them (`--`, `-w`, `-s SEP`).
            let args = sem::seq_args(&refs).ok()?;
            let (first, inc, last) = sem::seq_range(&args.nums).ok()?;
            Some(sem::seq_past_end(first, inc, last))
        }
        _ => None,
    };
    zero().unwrap_or(false)
}

/// `sleep` or `seq` with literal operands they reject: status 1 or 2.
pub(crate) fn builtin_fails(s: &ast::SimpleCommand) -> bool {
    let fails = || {
        let ok = match name_of(s)?.as_str() {
            "sleep" => match sleep_operands(s)? {
                Err(()) => false,
                Ok(ops) => {
                    let refs: Vec<&str> = ops.iter().map(String::as_str).collect();
                    sem::sleep_seconds(&refs).is_ok()
                }
            },
            "seq" => {
                let words = literal_words(s)?;
                let refs: Vec<&str> = words.iter().map(String::as_str).collect();
                sem::seq_args(&refs).is_ok_and(|a| sem::seq_range(&a.nums).is_ok())
            }
            _ => return None,
        };
        Some(!ok)
    };
    fails().unwrap_or(false)
}

/// `exit`'s operand as the host sees it.
pub(crate) enum ExitOperand {
    /// No operand: `exit` exits with the status before it.
    Bare,
    Known(String),
    /// Two or more: "too many arguments", status 1, no exit.
    Many,
}

/// The operand of an `exit` command when it is known before the run (a
/// redirect that can fail is the model's M26, on top). A word expands to nothing when it is an unquoted
/// substitution of a command that prints nothing (`$(true)`); `$X` of a
/// variable the list just set to literal text (`known`: `X=`, `X=1`) is that
/// text when quoted, and no field when unquoted and empty (an unquoted
/// non-empty value splits on IFS, which is not known). Known text next to
/// such a substitution is the operand (`exit 0"$(true)"` is `exit 0`).
pub(crate) fn exit_operand(
    s: &ast::SimpleCommand,
    known: &[(String, String)],
) -> Option<ExitOperand> {
    if name_of(s).as_deref() != Some("exit") {
        return None;
    }
    let mut ops = Vec::new();
    for w in &s.words[1..] {
        // `$X` just after `X=1`: its value, split into fields (`"$X"`: one).
        let value = |name: &String| {
            known
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
        };
        match w.parts.as_slice() {
            // Unquoted, only an empty value is known: it is no field
            // whatever IFS holds. A non-empty one splits on IFS, which the
            // script may set anywhere before the line, or the run may
            // inherit from the environment (`IFS=0; ... X=0; exit $X` exits
            // 2, fourth review), so its fields are the run's.
            [ast::WordPart::Param { name }] if value(name).is_some_and(|v| v.is_empty()) => {
                continue;
            }
            [ast::WordPart::DoubleQuoted { parts }]
                if let [ast::WordPart::Param { name }] = parts.as_slice()
                    && let Some(v) = value(name) =>
            {
                ops.push(v);
                continue;
            }
            _ => {}
        }
        let sh = shape(w)?;
        if sh.vanishes() {
            continue;
        }
        ops.push(sh.value()?);
    }
    Some(match ops.as_slice() {
        [] => ExitOperand::Bare,
        [n] => ExitOperand::Known(n.clone()),
        _ => ExitOperand::Many,
    })
}

/// The last command substitution of a word list, in expansion order.
fn last_subst<'a>(parts: &'a [ast::WordPart], last: &mut Option<&'a ast::Script>) {
    for p in parts {
        match p {
            ast::WordPart::CommandSubst { script } => *last = Some(script),
            ast::WordPart::DoubleQuoted { parts } => last_subst(parts, last),
            _ => {}
        }
    }
}

fn assign_only(s: &ast::SimpleCommand) -> bool {
    s.words.is_empty() && !s.assignments.is_empty()
}

/// The last capture of a command with no command name, in the order the
/// compiled plan runs them (redirect targets, then assignment values): its
/// status is the command's when no redirect fails (KC-R23).
pub(crate) fn last_capture(s: &ast::SimpleCommand) -> Option<&ast::Script> {
    let mut last = None;
    for r in &s.redirects {
        match &r.target {
            ast::RedirectTarget::Word { word } => last_subst(&word.parts, &mut last),
            ast::RedirectTarget::Heredoc { body, .. } => last_subst(&body.parts, &mut last),
            ast::RedirectTarget::Fd { .. } => {}
        }
    }
    for a in &s.assignments {
        last_subst(&a.value.parts, &mut last);
    }
    last
}

/// True when expanding the words of `s` can exit with status 2: `${X:?}` /
/// `${X?}` (KC-R27), or a `$(( ))` that can fault (KC-R28). Inside a
/// `$(...)` it ends only the capture, so substitution bodies are not looked
/// into.
pub(crate) fn expansion_may_fail(s: &ast::SimpleCommand) -> bool {
    s.words.iter().any(word_may_fail)
        || s.assignments.iter().any(|a| word_may_fail(&a.value))
        || s.redirects.iter().any(|r| match &r.target {
            ast::RedirectTarget::Word { word } => word_may_fail(word),
            ast::RedirectTarget::Heredoc { body, .. } => word_may_fail(body),
            ast::RedirectTarget::Fd { .. } => false,
        })
}

pub(crate) fn word_may_fail(w: &ast::Word) -> bool {
    parts_may_fail(&w.parts)
}

fn parts_may_fail(parts: &[ast::WordPart]) -> bool {
    parts.iter().any(|p| match p {
        ast::WordPart::ParamOp { op, word, .. } => {
            // `Shell::param`: `:?` / `?` on an unset or empty value, and a
            // trim (`%`, `%%`, `#`, `##`) whose matching work passes
            // `TRIM_BUDGET` (a long value), end with status 2.
            let trim_fails = op.is_trim();
            #[cfg(test)]
            let trim_fails =
                trim_fails && crate::model::planted() != crate::model::Plant::TrimCannotFail;
            matches!(op, ast::ParamOp::Error | ast::ParamOp::ErrorUnset)
                || trim_fails
                || parts_may_fail(word)
        }
        ast::WordPart::Arith { expr } => arith_value(expr).is_none(),
        ast::WordPart::DoubleQuoted { parts } => parts_may_fail(parts),
        _ => false,
    })
}

/// The value of a `$(( ))` expression that reads no variable and cannot
/// fault (a zero divisor, `INT64_MIN / -1` or `% -1`, a shift count outside
/// 0..=63), in signed 64-bit wrapping arithmetic as the compiled plan
/// computes it; None when it reads a variable, assigns, or faults.
fn arith_value(e: &ast::Arith) -> Option<i64> {
    use ast::{Arith as A, ArithOp as O};
    Some(match e {
        A::Num { value } => *value,
        A::Var { .. } | A::Assign { .. } => return None,
        A::Unary { op, arg } => {
            let a = arith_value(arg)?;
            match op {
                O::Neg => a.wrapping_neg(),
                O::Plus => a,
                O::Not => (a == 0) as i64,
                O::BitNot => !a,
                _ => return None,
            }
        }
        A::Binary { op, lhs, rhs } => {
            let a = arith_value(lhs)?;
            // `&&` / `||` evaluate the right side only when it decides.
            match op {
                O::And if a == 0 => return Some(0),
                O::Or if a != 0 => return Some(1),
                _ => {}
            }
            let b = arith_value(rhs)?;
            match op {
                O::Mul => a.wrapping_mul(b),
                O::Div | O::Rem if b == 0 || (a == i64::MIN && b == -1) => return None,
                O::Div => a / b,
                O::Rem => a % b,
                O::Add => a.wrapping_add(b),
                O::Sub => a.wrapping_sub(b),
                O::Shl | O::Shr if !(0..=63).contains(&b) => return None,
                O::Shl => a.wrapping_shl(b as u32),
                O::Shr => a >> b,
                O::Lt => (a < b) as i64,
                O::Le => (a <= b) as i64,
                O::Gt => (a > b) as i64,
                O::Ge => (a >= b) as i64,
                O::Eq => (a == b) as i64,
                O::Ne => (a != b) as i64,
                O::BitAnd => a & b,
                O::BitXor => a ^ b,
                O::BitOr => a | b,
                O::And | O::Or => (b != 0) as i64,
                _ => return None,
            }
        }
        A::Cond { cond, then, other } => {
            if arith_value(cond)? != 0 {
                arith_value(then)?
            } else {
                arith_value(other)?
            }
        }
    })
}

/// Variables set to literal text by an item that only assigns (`X=`,
/// `X=1`), updated over a list: any other item forgets them, and so does an
/// assignment to `IFS`.
pub(crate) fn update_known(known: &mut Vec<(String, String)>, item: &ast::AndOrList) {
    let s = match (&item.first, item.rest.is_empty()) {
        (p, true) if !p.negated && p.commands.len() == 1 => simple(&p.commands[0]),
        _ => None,
    };
    let Some(s) = s.filter(|s| assign_only(s)) else {
        known.clear();
        return;
    };
    for a in &s.assignments {
        known.retain(|(n, _)| n != &a.name);
        // Splitting depends on IFS: once it is assigned, nothing is known.
        if a.name == "IFS" {
            known.clear();
            return;
        }
        let mut value = String::new();
        let literal = a.value.parts.iter().all(|p| match p {
            ast::WordPart::Literal { text } | ast::WordPart::SingleQuoted { text } => {
                value.push_str(text);
                true
            }
            ast::WordPart::DoubleQuoted { parts } => parts.iter().all(|q| match q {
                ast::WordPart::Literal { text } => {
                    value.push_str(text);
                    true
                }
                _ => false,
            }),
            _ => false,
        });
        if literal {
            known.push((a.name.clone(), value));
        }
    }
    // `${X:=v}` / `${X=v}`, or `$((X = v))` and its compound forms, in a
    // value assigns X while the line expands: X is no longer known.
    fn assigned_by_operators(parts: &[ast::WordPart], out: &mut Vec<String>) {
        for p in parts {
            match p {
                ast::WordPart::ParamOp { name, op, word } => {
                    if matches!(op, ast::ParamOp::Assign | ast::ParamOp::AssignUnset) {
                        out.push(name.clone());
                    }
                    assigned_by_operators(word, out);
                }
                ast::WordPart::Arith { expr } => {
                    let mut stack = vec![expr];
                    while let Some(e) = stack.pop() {
                        match e {
                            ast::Arith::Num { .. } | ast::Arith::Var { .. } => {}
                            ast::Arith::Unary { arg, .. } => stack.push(arg),
                            ast::Arith::Binary { lhs, rhs, .. } => stack.extend([&**lhs, &**rhs]),
                            ast::Arith::Cond { cond, then, other } => {
                                stack.extend([&**cond, &**then, &**other])
                            }
                            ast::Arith::Assign { name, value, .. } => {
                                out.push(name.clone());
                                stack.push(value);
                            }
                        }
                    }
                }
                ast::WordPart::DoubleQuoted { parts } => assigned_by_operators(parts, out),
                _ => {}
            }
        }
    }
    let mut targets = Vec::new();
    for a in &s.assignments {
        assigned_by_operators(&a.value.parts, &mut targets);
    }
    known.retain(|(n, _)| !targets.contains(n));
}

/// A `for` list that expands to no items: empty, or only unquoted
/// substitutions of commands that print nothing (`for i in $(false)`).
pub(crate) fn no_items(f: &ast::ForLoop) -> bool {
    f.items
        .iter()
        .all(|w| shape(w).is_some_and(|s| s.vanishes()))
}

/// True when a `for` loop has exactly one item (literal or quoted words, one
/// of them not empty): its body runs once, with the status before the loop.
/// (Later runs start with the body's own status.)
pub(crate) fn one_item(f: &ast::ForLoop) -> bool {
    let fields: Option<usize> = f
        .items
        .iter()
        .map(|w| {
            let sh = shape(w)?;
            if sh.vanishes() {
                Some(0)
            } else if sh.has_slots() && !sh.quoted {
                None
            } else {
                Some(1)
            }
        })
        .sum();
    fields == Some(1)
}

/// A `for` list with at least one item: a quoted word, or one with literal
/// text and no unquoted expansion, is exactly one item.
pub(crate) fn some_item(f: &ast::ForLoop) -> bool {
    f.items
        .iter()
        .any(|w| pieces(w).is_some_and(|p| p.quoted || !p.known.is_empty()))
}

/// For tests: the status of `test ARGS` with literal arguments, through the
/// shared evaluator.
#[cfg(test)]
pub(crate) fn const_test(args: &[&str]) -> Option<i32> {
    let a: Vec<TestArg> = args.iter().map(|s| TestArg::Known(s)).collect();
    sem::eval_test(&a, false, &mut |_, _| None).status()
}

#[cfg(test)]
mod known_tests {
    use super::update_known;

    /// `${X:=v}` / `${X=v}` in an assignment's value assigns X while the
    /// line expands, so a value of X known from before is forgotten.
    #[test]
    fn an_assigning_operator_forgets_the_known_value() {
        for src in [
            "Y=${X:=0}",
            "Y=\"${X=1}\"",
            "Y=$((X = 2))",
            "Y=\"$((1 + (X += 1)))\"",
        ] {
            let script = kapsel_syntax::parse(src).unwrap();
            let mut known = vec![("X".to_string(), String::new())];
            update_known(&mut known, &script.items[0]);
            assert!(known.iter().all(|(n, _)| n != "X"), "{src}: {known:?}");
            assert!(known.iter().all(|(n, _)| n != "Y"), "{src}: {known:?}");
        }
        // A plain read keeps it.
        let script = kapsel_syntax::parse("Y=${X:-0}").unwrap();
        let mut known = vec![("X".to_string(), String::new())];
        update_known(&mut known, &script.items[0]);
        assert!(known.iter().any(|(n, _)| n == "X"));
    }
}
