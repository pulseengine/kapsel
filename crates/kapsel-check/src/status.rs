//! KS-R001's question about the right-hand side of `||`: can its status be
//! anything but 0? If it cannot, the `||` turns every failure of the command
//! before it into success, whatever the spelling (`|| true`, `|| true | cat`,
//! `|| ! false`, `|| exit 0`, `|| test 1`, `|| X=1`, `|| export X`, a loop
//! whose body ends in `:`).
//!
//! Deciding that for every right-hand side is impossible, so the check claims
//! only the constructs in the published list [`crate::r001::FORMS`]: each is
//! 0 by the definition of what it runs. Anything else counts as "can fail"
//! here (the other rules and the run still apply). `test` / `[`, `exit`'s
//! operand, `seq` and `sleep` are not re-implemented: they go through
//! `kapsel_plan::sem`, the code the host runs them with.
//!
//! One pass per right-hand side: every question about a node (does it always
//! end with 0, always fail, certainly exit, maybe exit) is answered once per
//! status before it and remembered, so the work grows with the size of the
//! tree, not with its depth (B2, third review: a nest of loops was
//! exponential).

use std::cell::RefCell;
use std::collections::HashMap;

use kapsel_ast as ast;
use kapsel_plan::sem::{self, TestArg};

use crate::literal_of;

fn text(src: &str, span: ast::Span) -> &str {
    src.get(span.start as usize..span.end as usize)
        .unwrap_or("")
        .trim()
}

fn simple(c: &ast::Command) -> Option<&ast::SimpleCommand> {
    match c {
        ast::Command::Simple(s) => Some(s),
        _ => None,
    }
}

fn name_of(s: &ast::SimpleCommand) -> Option<String> {
    s.words.first().and_then(literal_of)
}

/// `true` or `:`, with any arguments.
fn is_true(s: &ast::SimpleCommand) -> Option<String> {
    name_of(s).filter(|n| n == "true" || n == ":")
}

/// A command whose status is 0 unless writing its output fails: enough for a
/// bare `exit` after it to count as exiting 0. `echo` with literal operands,
/// or `printf` with a literal format whose every directive is one that
/// takes any argument (`%s`, `%b`, `%c`, `%%`, with flags, a width and a
/// precision written as digits), and literal arguments; in both cases with
/// no redirect, since a redirect can fail (`echo hi > /etc/nope` is 1).
/// `printf "%d" x`, `printf "%q"` (1) and a bare `printf` (2) fail
/// (fourth review).
fn is_echo_like(s: &ast::SimpleCommand) -> bool {
    if !s.redirects.is_empty() || !s.assignments.is_empty() {
        return false;
    }
    let Some(words) = s
        .words
        .iter()
        .map(literal_of)
        .collect::<Option<Vec<String>>>()
    else {
        return false;
    };
    match words.first().map(String::as_str) {
        Some("echo") => true,
        Some("printf") => {
            let mut ops = &words[1..];
            if ops.first().map(String::as_str) == Some("--") {
                ops = &ops[1..];
            }
            ops.first()
                .is_some_and(|f| !(f.starts_with('-') && f.len() > 1) && printf_format_ok(f))
        }
        _ => false,
    }
}

/// True when `printf` with these literal operands certainly fails, as the
/// host's `printf` reads them: no format (status 2), a format that starts
/// with `-` (2), or a directive it does not know (`%q`, a `%` with no
/// conversion: 1) that the first pass over the format reaches. `\c` in the
/// format, and `%b` (whose argument may hold `\c`), can stop the output
/// before it, so nothing after them is claimed. A number that does not
/// parse (`printf %d x`) is not modelled here.
fn printf_always_fails(ops: &[String]) -> bool {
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

fn quiet(s: &ast::SimpleCommand) -> bool {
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
struct Shape {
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

fn shape(w: &ast::Word) -> Option<Shape> {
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
enum TestFold {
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
fn test_status(s: &ast::SimpleCommand) -> Option<TestFold> {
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

fn test_why(s: &ast::SimpleCommand, value: &str) -> String {
    if s.words.iter().all(|w| literal_of(w).is_some()) {
        format!("tests constants and is always {value}")
    } else {
        format!(
            "is always {value}: it is {value} for every value its expansions can take (a quoted \
             expansion is one word, empty, an operator or any other word; the known text it \
             starts with decides a comparison; a substitution of a command that prints \
             nothing, like `$(false)`, expands to nothing)"
        )
    }
}

// ---- built-ins ---------------------------------------------------------------

/// What is known about the status of an `export` command, parsed the way
/// the host parses it (GNU options: `-p` anywhere, `--` ends the options).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Export {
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

fn export_model(s: &ast::SimpleCommand) -> Option<Export> {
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
fn literal_words(s: &ast::SimpleCommand) -> Option<Vec<String>> {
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
fn builtin_zero(s: &ast::SimpleCommand, src: &str) -> Option<String> {
    let t = text(src, s.span);
    match name_of(s)?.as_str() {
        "sleep" => {
            let ops = sleep_operands(s)?.ok()?;
            let refs: Vec<&str> = ops.iter().map(String::as_str).collect();
            sem::sleep_seconds(&refs).ok().map(|_| {
                format!("`{t}` waits for a duration it accepts and prints nothing: status 0")
            })
        }
        "seq" => {
            let words = literal_words(s)?;
            let refs: Vec<&str> = words.iter().map(String::as_str).collect();
            // Flags as the host's `seq` reads them (`--`, `-w`, `-s SEP`).
            let args = sem::seq_args(&refs).ok()?;
            let (first, inc, last) = sem::seq_range(&args.nums).ok()?;
            sem::seq_past_end(first, inc, last).then(|| {
                format!(
                    "`{t}` is an empty range: it prints nothing, so nothing can fail, and its \
                     status is 0"
                )
            })
        }
        _ => None,
    }
}

/// `sleep` or `seq` with literal operands they reject: status 1 or 2.
fn builtin_fails(s: &ast::SimpleCommand, src: &str) -> Option<String> {
    let t = text(src, s.span);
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
        "printf" => !printf_always_fails(&literal_words(s)?),
        _ => return None,
    };
    (!ok).then(|| format!("`{t}` has operands the built-in rejects, and always fails"))
}

// ---- the status before a command --------------------------------------------

/// What is known about the status before a command: a bare `exit` exits
/// with it. The right-hand side of `||` runs only after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Prev {
    Zero,
    Fails,
    Unknown,
}

/// `exit`'s operand as the host sees it.
enum Operand {
    /// No operand: `exit` exits with the status before it.
    Bare,
    Known(String),
    /// Two or more: "too many arguments", status 1, no exit.
    Many,
}

/// The operand of an `exit` command whose redirects cannot fail, when it is
/// known before the run. A word expands to nothing when it is an unquoted
/// substitution of a command that prints nothing (`$(true)`); `$X` of a
/// variable the list just set to literal text (`known`: `X=`, `X=1`) is that
/// text when quoted, and no field when unquoted and empty (an unquoted
/// non-empty value splits on IFS, which is not known). Known text next to
/// such a substitution is the operand (`exit 0"$(true)"` is `exit 0`).
fn exit_operand(s: &ast::SimpleCommand, known: &[(String, String)]) -> Option<Operand> {
    if name_of(s).as_deref() != Some("exit") || !quiet(s) {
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
        [] => Operand::Bare,
        [n] => Operand::Known(n.clone()),
        _ => Operand::Many,
    })
}

/// `exit N` where N, read as the host reads it, is 0 modulo 256, or a bare
/// `exit` when the status before it is known to be 0.
fn exit_zero(
    s: &ast::SimpleCommand,
    prev: Prev,
    known: &[(String, String)],
    src: &str,
) -> Option<String> {
    let t = text(src, s.span);
    match exit_operand(s, known)? {
        Operand::Bare if prev == Prev::Zero => Some(format!(
            "`{t}` has no operand once expanded and exits with the status of the command before \
             it, which is 0"
        )),
        Operand::Known(n) if sem::exit_status(&n) == Some(0) => Some(if n == "0" {
            format!("`{t}` always exits with status 0")
        } else {
            format!(
                "`{t}` exits with status 0 (the operand reads as the integer {}, and an exit \
                 status is taken modulo 256)",
                n.trim().parse::<i64>().unwrap_or(0)
            )
        }),
        _ => None,
    }
}

/// `exit` that certainly exits with a non-zero status: an operand that is
/// not 0 modulo 256 or not a number (status 2), or a bare `exit` after a
/// failure. (`exit 1 2` does not exit: too many arguments.)
fn exit_nonzero(s: &ast::SimpleCommand, prev: Prev, known: &[(String, String)]) -> bool {
    match exit_operand(s, known) {
        Some(Operand::Bare) => prev == Prev::Fails,
        Some(Operand::Known(n)) => sem::exit_status(&n) != Some(0),
        _ => false,
    }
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

fn last_assign_subst(s: &ast::SimpleCommand) -> Option<&ast::Script> {
    let mut last = None;
    for a in &s.assignments {
        last_subst(&a.value.parts, &mut last);
    }
    last
}

/// Variables set to literal text by an item that only assigns (`X=`,
/// `X=1`), updated over a list: any other item forgets them, and so does an
/// assignment to `IFS`.
fn update_known(known: &mut Vec<(String, String)>, item: &ast::AndOrList) {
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
fn no_items(f: &ast::ForLoop) -> bool {
    f.items
        .iter()
        .all(|w| shape(w).is_some_and(|s| s.vanishes()))
}

/// The status before the body of a `for` loop with exactly one item (literal
/// or quoted words, one of them not empty): the status before the loop, since
/// the body runs once. Unknown otherwise (later runs start with the body's
/// own status).
fn body_start(f: &ast::ForLoop, prev: Prev) -> Prev {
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
    if fields == Some(1) {
        prev
    } else {
        Prev::Unknown
    }
}

/// The status before a `while` / `until` loop's body: its condition's, 0
/// for `while` and non-zero for `until`.
fn body_first(w: &ast::WhileLoop) -> Prev {
    if w.until { Prev::Fails } else { Prev::Zero }
}

/// A `for` list with at least one item: a quoted word, or one with literal
/// text and no unquoted expansion, is exactly one item.
fn some_item(f: &ast::ForLoop) -> bool {
    f.items
        .iter()
        .any(|w| pieces(w).is_some_and(|p| p.quoted || !p.known.is_empty()))
}

// ---- the analysis --------------------------------------------------------------

/// The questions asked about a node, the key of the memo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Q {
    CmdZero,
    CmdFails(bool),
    CmdExitsZero,
    CmdExitsNonzero,
    CmdMayExit,
    CmdMayExitNonzero,
    NeverRuns,
    ListZero,
    ListFails,
    ListExits,
    ListMayExit,
    ListMayExitNonzero,
    ListExitsZero,
}

#[derive(Debug, Clone)]
enum V {
    Why(Option<String>),
    Bool(bool),
    Exits(Option<bool>),
}

impl V {
    fn why(self) -> Option<String> {
        match self {
            V::Why(w) => w,
            _ => unreachable!("a why"),
        }
    }
    fn bool(self) -> bool {
        match self {
            V::Bool(b) => b,
            _ => unreachable!("a bool"),
        }
    }
    fn exits(self) -> Option<bool> {
        match self {
            V::Exits(e) => e,
            _ => unreachable!("an exit"),
        }
    }
}

/// One and-or list, run in order: whether it certainly exits with status 0,
/// whether it may exit (and whether with a status that may not be 0), and
/// what is known about its status after.
struct Walk {
    exits_zero: Option<String>,
    exits_nonzero: bool,
    may_exit: bool,
    may_exit_nonzero: bool,
    after: Prev,
}

/// The node addresses stay put while one right-hand side is analysed (the
/// tree is borrowed), so an address names a node.
type Key = (usize, usize, Q, Prev);

struct A<'s> {
    src: &'s str,
    memo: RefCell<HashMap<Key, V>>,
}

fn cmd_key(c: &ast::Command, q: Q, prev: Prev) -> Key {
    (c as *const ast::Command as usize, 0, q, prev)
}

fn list_key(items: &[ast::AndOrList], q: Q) -> Key {
    list_key_from(items, q, Prev::Unknown)
}

fn list_key_from(items: &[ast::AndOrList], q: Q, start: Prev) -> Key {
    (items.as_ptr() as usize, items.len(), q, start)
}

impl A<'_> {
    fn cached(&self, k: Key, f: impl FnOnce(&Self) -> V) -> V {
        if let Some(v) = self.memo.borrow().get(&k) {
            return v.clone();
        }
        let v = f(self);
        self.memo.borrow_mut().insert(k, v.clone());
        v
    }

    // ---- commands ----

    /// Running `c` certainly exits with a non-zero status.
    fn command_exits_nonzero(&self, c: &ast::Command, prev: Prev) -> bool {
        self.cached(cmd_key(c, Q::CmdExitsNonzero, prev), |a| {
            V::Bool(match c {
                ast::Command::Simple(s) => exit_nonzero(s, prev, &[]),
                ast::Command::While(w) => {
                    a.list_exits(&w.condition, prev) == Some(false)
                        || (a.endless(w) && a.list_exits(&w.body, body_first(w)) == Some(false))
                }
                ast::Command::For(f) => some_item(f) && a.list_exits(&f.body, prev) == Some(false),
                // Only the first condition certainly runs.
                ast::Command::If(i) => a.list_exits(&i.branches[0].condition, prev) == Some(false),
                ast::Command::Brace(g) => a.list_exits(&g.body, prev) == Some(false),
                // No branch certainly runs: with no match the status is 0.
                ast::Command::Case(_) => false,
            })
        })
        .bool()
    }

    /// Why running `c` certainly ends the script with status 0 (`exit 0`,
    /// `while exit 0; ...`, a `for` with an item whose body does).
    fn command_exits_zero(&self, c: &ast::Command, prev: Prev) -> Option<String> {
        self.cached(cmd_key(c, Q::CmdExitsZero, prev), |a| {
            V::Why(match c {
                ast::Command::Simple(s) => exit_zero(s, prev, &[], a.src),
                ast::Command::While(w) => a.while_exits_zero(w, prev),
                ast::Command::For(f) if some_item(f) => a.list_exits_zero(&f.body, prev).map(|why| {
                    format!(
                        "the `for` loop runs its body at least once, and it exits with status 0 \
                         ({why})"
                    )
                }),
                ast::Command::For(_) => None,
                ast::Command::If(i) => a
                    .list_exits_zero(&i.branches[0].condition, prev)
                    .map(|why| format!("the `if` condition exits with status 0 ({why})")),
                ast::Command::Brace(g) => a
                    .list_exits_zero(&g.body, prev)
                    .map(|why| format!("the `{{ }}` group exits with status 0 ({why})")),
                ast::Command::Case(_) => None,
            })
        })
        .why()
    }

    /// Why running the `while` / `until` loop certainly ends the script with
    /// status 0: its condition does, or its condition never stops the loop
    /// (and never exits) and its body, which then certainly runs, does. The
    /// one rule for a loop that is a command of its own and for a loop
    /// nested in another loop's body (fourth review: `for i in a; do while
    /// true; do exit 0; done; done` was missed).
    fn while_exits_zero(&self, w: &ast::WhileLoop, prev: Prev) -> Option<String> {
        let kw = if w.until { "until" } else { "while" };
        if let Some(why) = self.list_exits_zero(&w.condition, prev) {
            return Some(format!(
                "the `{kw}` loop's condition exits with status 0 ({why})"
            ));
        }
        if !self.endless(w) {
            return None;
        }
        self.list_exits_zero(&w.body, body_first(w)).map(|why| {
            format!(
                "the `{kw}` loop's condition always lets the body run, and the body exits with \
                 status 0 ({why})"
            )
        })
    }

    /// True when the loop's condition never stops it and never exits: the
    /// loop ends only by an `exit` in its body, so it has no status of its
    /// own.
    fn endless(&self, w: &ast::WhileLoop) -> bool {
        if self.list_may_exit(&w.condition) {
            return false;
        }
        if w.until {
            self.list_fails(&w.condition).is_some()
        } else {
            self.list_zero(&w.condition).is_some()
        }
    }

    /// Why the loop's body never runs.
    fn never_runs(&self, c: &ast::Command) -> Option<String> {
        self.cached(cmd_key(c, Q::NeverRuns, Prev::Unknown), |a| {
            V::Why(match c {
                ast::Command::For(f) if no_items(f) => Some(format!(
                    "`{}` has no items, so its body never runs and its status is 0",
                    text(a.src, f.span)
                )),
                // `while <always fails>` / `until <always 0>`.
                ast::Command::While(w) if w.until => a.list_zero(&w.condition),
                ast::Command::While(w) => a.list_fails(&w.condition),
                _ => None,
            })
        })
        .why()
    }

    /// True when running `c` (as a pipeline of one) may run an `exit` that
    /// ends the script or the enclosing capture.
    fn command_may_exit(&self, c: &ast::Command) -> bool {
        self.cached(cmd_key(c, Q::CmdMayExit, Prev::Unknown), |a| {
            V::Bool(match c {
                ast::Command::Simple(s) => {
                    name_of(s).as_deref() == Some("exit")
                        && !matches!(exit_operand(s, &[]), Some(Operand::Many))
                }
                ast::Command::For(f) => a.never_runs(c).is_none() && a.list_may_exit(&f.body),
                ast::Command::While(w) => {
                    a.list_may_exit(&w.condition)
                        || (a.never_runs(c).is_none() && a.list_may_exit(&w.body))
                }
                ast::Command::If(i) => i.lists().into_iter().any(|l| a.list_may_exit(l)),
                ast::Command::Brace(g) => a.list_may_exit(&g.body),
                ast::Command::Case(k) => k.clauses.iter().any(|c| a.list_may_exit(&c.body)),
            })
        })
        .bool()
    }

    /// True when running `c` (as a pipeline of one, after status `prev`)
    /// may run an `exit` whose status is not certainly 0. `cat a && exit 0`
    /// may exit, but only with 0.
    fn command_may_exit_nonzero(&self, c: &ast::Command, prev: Prev) -> bool {
        self.cached(cmd_key(c, Q::CmdMayExitNonzero, prev), |a| {
            V::Bool(match c {
                ast::Command::Simple(s) => {
                    a.command_may_exit(c) && exit_zero(s, prev, &[], a.src).is_none()
                }
                ast::Command::For(f) => {
                    a.never_runs(c).is_none()
                        && a.list_may_exit_nonzero(&f.body, body_start(f, prev))
                }
                // Each run of the condition after the first starts with the
                // body's status.
                ast::Command::While(w) => {
                    a.list_may_exit_nonzero(&w.condition, Prev::Unknown)
                        || (a.never_runs(c).is_none()
                            && a.list_may_exit_nonzero(&w.body, body_first(w)))
                }
                // A body runs after its condition gave 0; an `elif` condition
                // and the `else` body after a condition gave non-zero.
                ast::Command::If(i) => {
                    i.branches.iter().enumerate().any(|(n, b)| {
                        let start = if n == 0 { prev } else { Prev::Fails };
                        a.list_may_exit_nonzero(&b.condition, start)
                            || a.list_may_exit_nonzero(&b.body, Prev::Zero)
                    }) || i
                        .else_body
                        .as_ref()
                        .is_some_and(|e| a.list_may_exit_nonzero(e, Prev::Fails))
                }
                ast::Command::Brace(g) => a.list_may_exit_nonzero(&g.body, prev),
                // A word with `$(...)` sets `$?` before a branch runs.
                ast::Command::Case(k) => k
                    .clauses
                    .iter()
                    .any(|c| a.list_may_exit_nonzero(&c.body, Prev::Unknown)),
            })
        })
        .bool()
    }

    /// Why `c` always has status 0, given the status before it.
    fn command_zero(&self, c: &ast::Command, prev: Prev) -> Option<String> {
        self.cached(cmd_key(c, Q::CmdZero, prev), |a| {
            V::Why(a.command_zero_uncached(c, prev))
        })
        .why()
    }

    fn command_zero_uncached(&self, c: &ast::Command, prev: Prev) -> Option<String> {
        if let Some(why) = self.command_exits_zero(c, prev) {
            return Some(why);
        }
        let src = self.src;
        match c {
            ast::Command::Simple(s) => {
                // A redirect that can fail makes the status non-zero.
                if !quiet(s) {
                    return None;
                }
                if let Some(n) = is_true(s) {
                    return Some(format!("`{n}` always has status 0"));
                }
                if test_status(s) == Some(TestFold::True) {
                    return Some(format!("`{}` {}", text(src, s.span), test_why(s, "true")));
                }
                if assign_only(s) {
                    let t = text(src, s.span);
                    return match last_assign_subst(s) {
                        None => Some(format!(
                            "`{t}` only assigns variables, with no command substitution, so its \
                             status is 0"
                        )),
                        Some(script) => self.list_zero(&script.items).map(|why| {
                            format!(
                                "`{t}` only assigns variables, and its status is that of its \
                                 last command substitution, which is always 0 ({why})"
                            )
                        }),
                    };
                }
                if export_model(s) == Some(Export::Zero) {
                    return Some(format!(
                        "`{}` exports valid names, as the host reads its operands and flags, and \
                         always has status 0",
                        text(src, s.span)
                    ));
                }
                builtin_zero(s, src)
            }
            ast::Command::For(f) => {
                if let Some(why) = self.never_runs(c) {
                    return Some(why);
                }
                self.list_zero_from(&f.body, body_start(f, prev)).map(|why| {
                    format!(
                        "the `for` loop's body always ends with status 0 ({why}), and a loop with \
                         no items has status 0 too"
                    )
                })
            }
            ast::Command::While(w) => {
                let kw = if w.until { "until" } else { "while" };
                if let Some(why) = self.never_runs(c) {
                    return Some(format!(
                        "the `{kw}` loop's body never runs ({why}), so the loop's status is 0"
                    ));
                }
                // A condition that may exit can end the script with any
                // status; one that never stops the loop leaves it no status
                // of its own (the body exiting 0 was answered above, by
                // `command_exits_zero`).
                if self.list_may_exit(&w.condition) || self.endless(w) {
                    return None;
                }
                self.list_zero(&w.body).map(|why| {
                    format!(
                        "the `{kw}` loop's body always ends with status 0 ({why}), and a loop whose \
                         body does not run has status 0 too"
                    )
                })
            }
            ast::Command::If(i) => {
                // A condition that may exit with a non-zero status can end
                // the script with it.
                for (n, b) in i.branches.iter().enumerate() {
                    let start = if n == 0 { prev } else { Prev::Fails };
                    if self.list_may_exit_nonzero(&b.condition, start) {
                        return None;
                    }
                }
                let mut whys = Vec::new();
                for b in &i.branches {
                    whys.push(self.list_zero_from(&b.body, Prev::Zero)?);
                }
                if let Some(e) = &i.else_body {
                    whys.push(self.list_zero_from(e, Prev::Fails)?);
                }
                let none_taken = if i.else_body.is_none() {
                    ", and with no branch taken its status is 0"
                } else {
                    ""
                };
                Some(format!(
                    "every branch of the `if` ends with status 0 ({}){none_taken}",
                    whys.join("; ")
                ))
            }
            ast::Command::Brace(g) => self
                .list_zero_from(&g.body, prev)
                .map(|why| format!("the `{{ }}` group ends with status 0 ({why})")),
            // With no match, or an empty branch, the status is 0; otherwise
            // the branch's last command's.
            ast::Command::Case(k) => {
                let mut whys = Vec::new();
                for c in &k.clauses {
                    if c.body.is_empty() {
                        continue;
                    }
                    whys.push(self.list_zero_from(&c.body, Prev::Unknown)?);
                }
                Some(if whys.is_empty() {
                    "every branch of the `case` is empty, and with no match its status is 0 too"
                        .to_string()
                } else {
                    format!(
                        "every branch of the `case` ends with status 0 ({}), and with no match \
                         its status is 0 too",
                        whys.join("; ")
                    )
                })
            }
        }
    }

    /// Why `c`, as the last stage of a pipeline (`multi`: of two or more,
    /// where it is its own scope), always has a non-zero status.
    fn command_fails(&self, c: &ast::Command, prev: Prev, multi: bool) -> Option<String> {
        self.cached(cmd_key(c, Q::CmdFails(multi), prev), |a| {
            V::Why(a.command_fails_uncached(c, prev, multi))
        })
        .why()
    }

    fn command_fails_uncached(&self, c: &ast::Command, prev: Prev, multi: bool) -> Option<String> {
        // The stage ends with the exit's status (a bare `exit`: the status
        // before the pipeline).
        if multi && self.command_exits_nonzero(c, prev) {
            return Some(
                "the last stage exits with a non-zero status, which ends only the stage"
                    .to_string(),
            );
        }
        // A failed redirect gives status 1 too, so redirects do not matter
        // here.
        match c {
            ast::Command::Simple(s) => {
                let t = text(self.src, s.span);
                if name_of(s).as_deref() == Some("false") {
                    return Some("`false` always has status 1".to_string());
                }
                if matches!(exit_operand(s, &[]), Some(Operand::Many)) {
                    return Some(format!(
                        "`{t}` has more than one operand: too many arguments, status 1, and it \
                         does not exit"
                    ));
                }
                if let Some(why) = builtin_fails(s, self.src) {
                    return Some(why);
                }
                match test_status(s) {
                    Some(TestFold::False) => {
                        return Some(format!("`{t}` {}", test_why(s, "false")));
                    }
                    Some(TestFold::Fails) => {
                        return Some(format!(
                            "`{t}` is false or not well-formed for every value its expansions \
                             can take"
                        ));
                    }
                    Some(TestFold::Malformed) => {
                        return Some(format!(
                            "`{t}` is not a well-formed test for any value its expansions can \
                             take, and always has status 2"
                        ));
                    }
                    _ => {}
                }
                if export_model(s) == Some(Export::Fails) {
                    return Some(format!(
                        "`{t}` exports a name that is not valid, or passes a flag `export` \
                         rejects, and fails"
                    ));
                }
                if assign_only(s)
                    && last_assign_subst(s)
                        .is_some_and(|script| self.list_fails(&script.items).is_some())
                {
                    return Some(format!(
                        "`{t}` only assigns variables, and its last command substitution always \
                         fails"
                    ));
                }
                None
            }
            ast::Command::For(f) if some_item(f) => self
                .list_fails_from(&f.body, body_start(f, prev))
                .map(|why| {
                    format!(
                        "the `for` loop runs its body, which always ends with a failure ({why})"
                    )
                }),
            ast::Command::Brace(g) => self
                .list_fails_from(&g.body, prev)
                .map(|why| format!("the `{{ }}` group always ends with a failure ({why})")),
            _ => None,
        }
    }

    // ---- pipelines ----

    /// Why the pipeline (`negated`, `commands`) always has status 0, given
    /// the status before it.
    fn pipeline_zero_parts(
        &self,
        negated: bool,
        commands: &[ast::Command],
        span: ast::Span,
        prev: Prev,
    ) -> Option<String> {
        if negated {
            // `! exit 0` exits before the `!` applies.
            if let [c] = commands
                && let Some(why) = self.command_exits_zero(c, prev)
            {
                return Some(why);
            }
            // `! exit 0 > f`: it exits 0, or its redirect fails (status 1),
            // which the `!` makes 0.
            if let [ast::Command::Simple(s)] = commands
                && !quiet(s)
                && let Some(why) = exit_zero(
                    &ast::SimpleCommand {
                        redirects: vec![],
                        ..s.clone()
                    },
                    prev,
                    &[],
                    self.src,
                )
            {
                return Some(format!(
                    "{why} when its redirect works; when the redirect fails the status is 1, \
                     and `!` makes it 0"
                ));
            }
            let multi = commands.len() > 1;
            return self
                .command_fails(commands.last()?, prev, multi)
                .map(|why| {
                    format!(
                        "`{}` negates a command that always fails ({why})",
                        text(self.src, span)
                    )
                });
        }
        // In a pipeline of two or more the last stage is its own scope: an
        // `exit` there ends the stage with its status (a bare one: the status
        // before the pipeline), which is the pipeline's.
        self.command_zero(commands.last()?, prev)
    }

    fn pipeline_zero(&self, p: &ast::Pipeline, prev: Prev) -> Option<String> {
        self.pipeline_zero_parts(p.negated, &p.commands, p.span, prev)
    }

    /// Why the pipeline always has a non-zero status (and does not exit).
    fn pipeline_fails(&self, p: &ast::Pipeline, prev: Prev) -> Option<String> {
        let multi = p.commands.len() > 1;
        if !multi && self.command_exits_zero(&p.commands[0], prev).is_some() {
            return None;
        }
        if p.negated {
            return self.pipeline_zero_parts(false, &p.commands, p.span, prev);
        }
        self.command_fails(p.commands.last()?, prev, multi)
    }

    /// What is known about a pipeline's status.
    fn pipeline_prev(&self, p: &ast::Pipeline, prev: Prev) -> Prev {
        if self.pipeline_zero(p, prev).is_some() {
            Prev::Zero
        } else if self.pipeline_fails(p, prev).is_some() {
            Prev::Fails
        } else {
            Prev::Unknown
        }
    }

    /// Why an and-or list always has status 0.
    fn and_or_zero(&self, item: &ast::AndOrList, prev: Prev) -> Option<String> {
        let mut why = self.pipeline_zero(&item.first, prev);
        for (op, p) in &item.rest {
            why = match op {
                // `a && b` runs b only after a succeeded: 0 only if both are.
                ast::AndOrOp::And => why.and_then(|_| self.pipeline_zero(p, Prev::Zero)),
                // `a || b`: 0 if a always is (b never runs), else b decides.
                ast::AndOrOp::Or => why.or_else(|| self.pipeline_zero(p, Prev::Fails)),
            };
        }
        why
    }

    fn walk(&self, item: &ast::AndOrList, prev: Prev, known: &[(String, String)]) -> Walk {
        let mut state = prev;
        let mut may_exit = false;
        let mut may_exit_nonzero = false;
        let pipes = std::iter::once((None, &item.first))
            .chain(item.rest.iter().map(|(op, p)| (Some(*op), p)));
        for (op, p) in pipes {
            // Whether the pipeline runs: certainly, maybe, or never; and the
            // status before it when it runs.
            let (certain, before) = match (op, state) {
                (None, _) => (true, prev),
                (Some(ast::AndOrOp::And), Prev::Fails) | (Some(ast::AndOrOp::Or), Prev::Zero) => {
                    continue;
                }
                (Some(ast::AndOrOp::And), s) => (s == Prev::Zero, Prev::Zero),
                (Some(ast::AndOrOp::Or), s) => (s == Prev::Fails, Prev::Fails),
            };
            // Only the first pipeline sees the variables the list emptied.
            let empt: &[(String, String)] = if op.is_none() { known } else { &[] };
            if let [c] = p.commands.as_slice() {
                let exits_zero = match c {
                    ast::Command::Simple(s) => exit_zero(s, before, empt, self.src),
                    _ => self.command_exits_zero(c, before),
                };
                // An earlier pipeline of the item that may have exited with
                // another status keeps this from being the item's certain end.
                if certain
                    && !may_exit_nonzero
                    && let Some(why) = exits_zero.clone()
                {
                    return Walk {
                        exits_zero: Some(why),
                        exits_nonzero: false,
                        may_exit: true,
                        may_exit_nonzero: false,
                        after: Prev::Zero,
                    };
                }
                let exits_nonzero = match c {
                    ast::Command::Simple(s) => exit_nonzero(s, before, empt),
                    _ => self.command_exits_nonzero(c, before),
                };
                if certain && exits_nonzero {
                    return Walk {
                        exits_zero: None,
                        exits_nonzero: true,
                        may_exit: true,
                        may_exit_nonzero: true,
                        after: Prev::Fails,
                    };
                }
                may_exit |= self.command_may_exit(c);
                may_exit_nonzero |= match c {
                    ast::Command::Simple(_) => self.command_may_exit(c) && exits_zero.is_none(),
                    _ => self.command_may_exit_nonzero(c, before),
                };
            }
            let after = self.pipeline_prev(p, before);
            state = if certain {
                after
            } else {
                // Skipped, the status is the one that skipped it.
                match (op, after) {
                    (Some(ast::AndOrOp::And), Prev::Fails) => Prev::Fails,
                    (Some(ast::AndOrOp::Or), Prev::Zero) => Prev::Zero,
                    _ => Prev::Unknown,
                }
            };
        }
        // `echo` / `printf` that cannot fail but for writing count as 0, for
        // a bare `exit` after them.
        if item.rest.is_empty()
            && !item.first.negated
            && let [ast::Command::Simple(s)] = item.first.commands.as_slice()
            && is_echo_like(s)
        {
            state = Prev::Zero;
        }
        Walk {
            exits_zero: None,
            exits_nonzero: false,
            may_exit,
            may_exit_nonzero,
            after: state,
        }
    }

    /// The walk of each item of a list in order, with the status before it.
    fn walks(&self, items: &[ast::AndOrList], start: Prev) -> Vec<(Walk, Prev)> {
        let mut prev = start;
        let mut known = Vec::new();
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let w = self.walk(item, prev, &known);
            let before = prev;
            prev = w.after;
            update_known(&mut known, item);
            let stop = w.exits_zero.is_some() || w.exits_nonzero;
            out.push((w, before));
            if stop {
                break;
            }
        }
        out
    }

    // ---- lists ----

    /// True when running the list may run an `exit` that ends the script
    /// (or the enclosing capture). A stage of a pipeline of two or more is
    /// its own scope, so an `exit` there ends only the stage; a loop body
    /// that never runs and a pipeline that `&&` / `||` skip run no `exit`.
    fn list_may_exit(&self, items: &[ast::AndOrList]) -> bool {
        self.cached(list_key(items, Q::ListMayExit), |a| {
            V::Bool(
                a.walks(items, Prev::Unknown)
                    .iter()
                    .any(|(w, _)| w.may_exit),
            )
        })
        .bool()
    }

    /// True when running the list (after status `start`) may run an `exit`
    /// whose status is not certainly 0.
    fn list_may_exit_nonzero(&self, items: &[ast::AndOrList], start: Prev) -> bool {
        self.cached(list_key_from(items, Q::ListMayExitNonzero, start), |a| {
            V::Bool(
                a.walks(items, start)
                    .iter()
                    .any(|(w, _)| w.may_exit_nonzero),
            )
        })
        .bool()
    }

    /// Why running the list certainly ends the script with status 0.
    fn list_exits_zero(&self, items: &[ast::AndOrList], start: Prev) -> Option<String> {
        self.cached(list_key_from(items, Q::ListExitsZero, start), |a| {
            V::Why(
                // An item before it that may exit only with status 0 does
                // not change the status the script ends with.
                a.walks(items, start)
                    .into_iter()
                    .find(|(w, _)| w.exits_zero.is_some() || w.may_exit_nonzero)
                    .and_then(|(w, _)| w.exits_zero),
            )
        })
        .why()
    }

    /// Whether running the list certainly exits: Some(true) with status 0,
    /// Some(false) with a non-zero status; None when it may not exit.
    fn list_exits(&self, items: &[ast::AndOrList], start: Prev) -> Option<bool> {
        self.cached(list_key_from(items, Q::ListExits, start), |a| {
            for (w, _) in a.walks(items, start) {
                if w.exits_zero.is_some() {
                    return V::Exits(Some(true));
                }
                if w.exits_nonzero {
                    return V::Exits(Some(false));
                }
                if w.may_exit {
                    return V::Exits(None);
                }
            }
            V::Exits(None)
        })
        .exits()
    }

    /// Why a command list (a loop body, a capture) always ends with status
    /// 0: an item that certainly exits with status 0 ends it, or no item may
    /// exit and the last one always has status 0.
    fn list_zero(&self, items: &[ast::AndOrList]) -> Option<String> {
        self.list_zero_from(items, Prev::Unknown)
    }

    /// [`Self::list_zero`] with the status before the first item known.
    fn list_zero_from(&self, items: &[ast::AndOrList], start: Prev) -> Option<String> {
        self.cached(list_key_from(items, Q::ListZero, start), |a| {
            let mut why = None;
            let mut exits_zero_maybe = false;
            for ((w, before), item) in a.walks(items, start).into_iter().zip(items) {
                // Nothing after an unconditional exit runs.
                if w.exits_zero.is_some() {
                    return V::Why(w.exits_zero);
                }
                // `cat a || exit 1; true` can end with status 1. An item that
                // may exit only with status 0 (`cat a && exit 0; true`) ends
                // the list with 0 or goes on (fourth review).
                if w.may_exit_nonzero {
                    return V::Why(None);
                }
                exits_zero_maybe |= w.may_exit;
                why = a.and_or_zero(item, before);
            }
            V::Why(why.map(|why| {
                if exits_zero_maybe {
                    format!("{why}; every `exit` that may run before it exits with status 0")
                } else {
                    why
                }
            }))
        })
        .why()
    }

    /// Why a command list (a loop condition, a body) always ends with a
    /// non-zero status, without exiting.
    fn list_fails(&self, items: &[ast::AndOrList]) -> Option<String> {
        self.list_fails_from(items, Prev::Unknown)
    }

    /// [`Self::list_fails`] with the status before the first item known.
    fn list_fails_from(&self, items: &[ast::AndOrList], start: Prev) -> Option<String> {
        self.cached(list_key_from(items, Q::ListFails, start), |a| {
            let walks = a.walks(items, start);
            if walks.len() < items.len() || walks.iter().any(|(w, _)| w.may_exit) {
                return V::Why(None);
            }
            let (Some(last), Some((w, before))) = (items.last(), walks.last()) else {
                return V::Why(None);
            };
            if w.after != Prev::Fails {
                return V::Why(None);
            }
            V::Why(Some(if last.rest.is_empty() {
                a.pipeline_fails(&last.first, *before)
                    .unwrap_or_else(|| format!("`{}` always fails", text(a.src, last.span)))
            } else {
                format!("`{}` always fails", text(a.src, last.span))
            }))
        })
        .why()
    }
}

/// KS-R001's question for the right-hand side of `||` (which runs only after
/// a failure): why it cannot fail. Besides a status that is always 0, a
/// pipeline with `true` or `:` as a stage is refused here: the stage does no
/// work whose failure could be reported, whatever the other stages do. (Its
/// status is not always 0, so inside a loop body it does not count as 0.)
pub(crate) fn rhs_zero(p: &ast::Pipeline, src: &str) -> Option<String> {
    if !p.negated && p.commands.len() > 1 {
        for c in &p.commands {
            if let Some(n) = simple(c).and_then(is_true) {
                return Some(format!(
                    "the pipeline `{}` has `{n}` as a stage: it does no work whose failure the \
                     status could report, and the stages after it read nothing",
                    text(src, p.span)
                ));
            }
        }
    }
    let a = A {
        src,
        memo: RefCell::new(HashMap::new()),
    };
    a.pipeline_zero(p, Prev::Fails)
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
