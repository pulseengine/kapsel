//! The meaning of `test` / `[`, of `exit`'s operand, of a valid variable
//! name, and of the operands of `seq` and `sleep`, written once. The host
//! (`kapsel-host`) runs these built-ins with this code; the check stage
//! (`kapsel-check`) folds them with the same code when what decides their
//! status is known before the run (KS-R001, KS-R018). Two implementations
//! drifted apart once (the second v0.3.0 review: `exit -256`, `test x -o y`),
//! so there is one.
//!
//! Pure: no I/O. The file tests (`-e`, `-f`, ...) go through a callback the
//! caller supplies; the check stage answers "unknown". An empty path names no
//! file, so a file test on `""` is false without asking the callback.

use std::cmp::Ordering;

/// The status `exit OPERAND` exits with, or None when the operand is not a
/// number (the host then reports "numeric argument required" and exits 2).
/// Surrounding white space is ignored, a sign is allowed, and the value is
/// taken modulo 256: `exit -256`, `exit +0` and `exit " 0"` all exit 0.
pub fn exit_status(operand: &str) -> Option<u8> {
    operand
        .trim()
        .parse::<i64>()
        .ok()
        .map(|n| n.rem_euclid(256) as u8)
}

/// A name `export` and assignments accept: a letter or `_`, then letters,
/// digits and `_`.
pub fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    matches!(c.next(), Some(x) if x.is_ascii_alphabetic() || x == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// Why `seq`'s operands (after its flags) are not a range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeqError {
    /// No operand.
    Missing,
    /// More than three; the index of the first extra one.
    Extra(usize),
    /// The operand at this index is not a finite number.
    Invalid(usize),
    /// The increment is 0.
    ZeroIncrement,
}

/// `seq`'s arguments split into its flags and its operands, as the host
/// reads them: `-s SEP`, `--separator SEP` or `-sSEP`; `-w` or
/// `--equal-width`; `--` ends the flags; a word that starts with `-` and then
/// a digit or `.` is a (negative) operand. Flags and operands may mix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeqArgs<'a> {
    /// The separator (`-s`), or None for a newline.
    pub sep: Option<&'a str>,
    /// `-w`: pad to equal width.
    pub equal: bool,
    pub nums: Vec<&'a str>,
}

/// Why `seq`'s flags are not ones it accepts (status 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeqFlagError {
    /// `-s` or `--separator` as the last argument.
    MissingSeparator,
    /// A flag `seq` does not know.
    Unknown(String),
}

/// Splits `seq`'s arguments the way the host's `seq` does (the check stage
/// reads literal operands with the same function).
pub fn seq_args<'a>(a: &[&'a str]) -> Result<SeqArgs<'a>, SeqFlagError> {
    let mut out = SeqArgs {
        sep: None,
        equal: false,
        nums: Vec::new(),
    };
    let mut i = 0;
    while i < a.len() {
        let x = a[i];
        i += 1;
        let numlike = x.len() > 1
            && x.starts_with('-')
            && x[1..].starts_with(|c: char| c.is_ascii_digit() || c == '.');
        if x == "-s" || x == "--separator" {
            let Some(s) = a.get(i) else {
                return Err(SeqFlagError::MissingSeparator);
            };
            out.sep = Some(s);
            i += 1;
        } else if let Some(s) = x.strip_prefix("-s").filter(|_| !numlike) {
            out.sep = Some(s);
        } else if x == "-w" || x == "--equal-width" {
            out.equal = true;
        } else if x == "--" {
            out.nums.extend_from_slice(&a[i..]);
            break;
        } else if x.starts_with('-') && x.len() > 1 && !numlike {
            return Err(SeqFlagError::Unknown(x.to_string()));
        } else {
            out.nums.push(x);
        }
    }
    Ok(out)
}

/// `seq`'s operands as `(first, increment, last)`: `LAST`, `FIRST LAST` or
/// `FIRST INCREMENT LAST`, each a finite number (surrounding white space is
/// ignored).
pub fn seq_range(nums: &[&str]) -> Result<(f64, f64, f64), SeqError> {
    if nums.is_empty() {
        return Err(SeqError::Missing);
    }
    if nums.len() > 3 {
        return Err(SeqError::Extra(3));
    }
    let mut vals = Vec::with_capacity(3);
    for (i, n) in nums.iter().enumerate() {
        match n.trim().parse::<f64>() {
            Ok(v) if v.is_finite() => vals.push(v),
            _ => return Err(SeqError::Invalid(i)),
        }
    }
    let (first, inc, last) = match vals.as_slice() {
        [l] => (1.0, 1.0, *l),
        [f, l] => (*f, 1.0, *l),
        [f, i, l, ..] => (*f, *i, *l),
        [] => unreachable!("checked above"),
    };
    if inc == 0.0 {
        return Err(SeqError::ZeroIncrement);
    }
    Ok((first, inc, last))
}

/// True when the value `v` is past the end of the range (`seq` stops before
/// printing it). A range whose first value is past its end prints nothing.
pub fn seq_past_end(v: f64, inc: f64, last: f64) -> bool {
    (inc > 0.0 && v > last + 1e-9) || (inc < 0.0 && v < last - 1e-9)
}

/// The total seconds `sleep`'s operands (after its flags) ask for: each a
/// non-negative finite number with an optional unit `s`, `m`, `h` or `d`.
/// `Err(Some(operand))` names the first operand that is not one; `Err(None)`
/// means there is no operand.
pub fn sleep_seconds<'a>(operands: &[&'a str]) -> Result<f64, Option<&'a str>> {
    if operands.is_empty() {
        return Err(None);
    }
    let mut total = 0.0f64;
    for o in operands {
        let (num, mult) = match o.chars().last() {
            Some('s') => (&o[..o.len() - 1], 1.0),
            Some('m') => (&o[..o.len() - 1], 60.0),
            Some('h') => (&o[..o.len() - 1], 3600.0),
            Some('d') => (&o[..o.len() - 1], 86400.0),
            _ => (*o, 1.0),
        };
        match num.parse::<f64>() {
            Ok(v) if v >= 0.0 && v.is_finite() => total += v * mult,
            _ => return Err(Some(o)),
        }
    }
    // The host can only wait for a duration std can represent.
    if !total.is_finite() || std::time::Duration::try_from_secs_f64(total).is_err() {
        return Err(operands.first().copied());
    }
    Ok(total)
}

/// One argument of `test` as the evaluator sees it. The host passes only
/// [`TestArg::Known`]. The check stage stands for a value only the run knows
/// with one of the other kinds, and tries every kind the value can take
/// (each operator it can equal, the empty string, a `-` word, another word),
/// so the parse itself never depends on the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestArg<'a> {
    /// Its value.
    Known(&'a str),
    /// A value only the run knows that is not empty, is none of the words
    /// `test` treats as operators (nor `]`), and does not start with `-`.
    /// It starts with `lead`. Two arguments with the same `id` have the same
    /// value (the same word, expanded twice with no side effect).
    Word { lead: &'a str, id: Option<u32> },
    /// A value only the run knows that starts with `-` and is not an
    /// operator of `test`: exactly two characters long (`short`, read as an
    /// unsupported unary operator), or another length. It starts with `lead`
    /// (at least `-`); `id` as for [`TestArg::Word`].
    Dash {
        short: bool,
        lead: &'a str,
        id: Option<u32>,
    },
}

impl<'a> TestArg<'a> {
    /// The known text the value starts with, and whether that is all of it.
    fn prefix(&self) -> (&'a str, bool) {
        match *self {
            TestArg::Known(v) => (v, true),
            TestArg::Word { lead, .. } => (lead, false),
            TestArg::Dash { lead, .. } => (if lead.is_empty() { "-" } else { lead }, false),
        }
    }

    fn id(&self) -> Option<u32> {
        match *self {
            TestArg::Known(_) => None,
            TestArg::Word { id, .. } | TestArg::Dash { id, .. } => id,
        }
    }
}

/// The result of `test`: its status, or that it depends on the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestOutcome {
    /// Status 0.
    True,
    /// Status 1.
    False,
    /// Status 2, with the message the host prints.
    Error(String),
    /// Only the run can tell (a value or a file test is not known).
    Unknown,
}

impl TestOutcome {
    /// The exit status, if known.
    pub fn status(&self) -> Option<i32> {
        match self {
            TestOutcome::True => Some(0),
            TestOutcome::False => Some(1),
            TestOutcome::Error(_) => Some(2),
            TestOutcome::Unknown => None,
        }
    }
}

/// The unary operators `test` supports.
pub const TEST_UNARY: &[&str] = &[
    "-e", "-f", "-d", "-r", "-w", "-x", "-s", "-z", "-n", "-L", "-h",
];
/// The binary operators `test` supports.
pub const TEST_BINARY: &[&str] = &[
    "=", "==", "!=", "<", ">", "-eq", "-ne", "-lt", "-le", "-gt", "-ge",
];

/// The other words `test` treats as operators.
pub const TEST_OTHER: &[&str] = &["!", "-a", "-o", "(", ")"];

fn supported_ops() -> String {
    format!(
        "{} {} {}",
        TEST_UNARY.join(" "),
        TEST_BINARY.join(" "),
        TEST_OTHER.join(" ")
    )
}

/// True when a value starting with `lead` (and continuing with anything)
/// may read as an integer the way the comparisons read one: surrounding
/// white space, an optional sign, then digits.
pub fn may_be_integer(lead: &str) -> bool {
    let s = lead.trim_start();
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    let rest = s.trim_start_matches(|c: char| c.is_ascii_digit());
    rest.is_empty() || (rest.len() < s.len() && rest.chars().all(char::is_whitespace))
}

/// The order of two values when what is known about them decides it.
fn compare(l: TestArg<'_>, r: TestArg<'_>) -> Option<Ordering> {
    if let (TestArg::Known(a), TestArg::Known(b)) = (l, r) {
        return Some(a.cmp(b));
    }
    if l.id().is_some() && l.id() == r.id() {
        return Some(Ordering::Equal);
    }
    // The empty string against a value that is never empty.
    match (l, r) {
        (TestArg::Known(""), _) => return Some(Ordering::Less),
        (_, TestArg::Known("")) => return Some(Ordering::Greater),
        _ => {}
    }
    let ((a, a_all), (b, b_all)) = (l.prefix(), r.prefix());
    let (a, b) = (a.as_bytes(), b.as_bytes());
    // The first byte where the known texts differ decides (byte order, as
    // the host compares strings).
    if let Some(i) = (0..a.len().min(b.len())).find(|&i| a[i] != b[i]) {
        return Some(a[i].cmp(&b[i]));
    }
    // One is a complete value that is a proper prefix of the other's known
    // text: it is shorter, so less.
    if a_all && a.len() < b.len() {
        return Some(Ordering::Less);
    }
    if b_all && b.len() < a.len() {
        return Some(Ordering::Greater);
    }
    None
}

/// True when two values certainly differ by their kind: a `Word` never starts
/// with `-` and a `Dash` always does, and neither is an operator of `test`
/// (nor `]`).
fn unequal(l: TestArg<'_>, r: TestArg<'_>) -> bool {
    let operator = |s: &str| {
        s == "]" || TEST_UNARY.contains(&s) || TEST_BINARY.contains(&s) || TEST_OTHER.contains(&s)
    };
    match (l, r) {
        (TestArg::Word { .. }, TestArg::Dash { .. })
        | (TestArg::Dash { .. }, TestArg::Word { .. }) => true,
        (TestArg::Known(s), TestArg::Word { .. }) | (TestArg::Word { .. }, TestArg::Known(s)) => {
            operator(s) || s.starts_with('-')
        }
        (TestArg::Known(s), TestArg::Dash { .. }) | (TestArg::Dash { .. }, TestArg::Known(s)) => {
            operator(s) || !s.starts_with('-')
        }
        _ => false,
    }
}

/// Evaluates `test ARGS` (`bracket` false) or `[ ARGS ]` (`bracket` true,
/// the last argument must be `]`). `file_test(op, path)` answers a file
/// operator (`-e`, `-f`, `-d`, `-r`, `-w`, `-x`, `-s`, `-L`, `-h`) for a
/// known, non-empty path; None means unknown. An empty path names no file.
///
/// The grammar: `-o` binds loosest, then `-a`, then `!`, then `( ... )`,
/// binary and unary primaries, and a lone word (true when non-empty). Both
/// sides of `-o` / `-a` are evaluated, so an error on either side is the
/// result.
pub fn eval_test(
    args: &[TestArg<'_>],
    bracket: bool,
    file_test: &mut dyn FnMut(&str, &str) -> Option<bool>,
) -> TestOutcome {
    let mut t = args;
    if bracket {
        match t.split_last() {
            Some((TestArg::Known("]"), rest)) => t = rest,
            // A `Word` or `Dash` is never `]`.
            _ => return TestOutcome::Error("missing ']'".into()),
        }
    }
    if t.is_empty() {
        return TestOutcome::False;
    }
    let mut p = Parser {
        t,
        pos: 0,
        file_test,
    };
    match p.or() {
        Ok(v) if p.pos >= p.t.len() => match v {
            Some(true) => TestOutcome::True,
            Some(false) => TestOutcome::False,
            None => TestOutcome::Unknown,
        },
        Ok(_) => match p.t[p.pos] {
            TestArg::Known(left) => TestOutcome::Error(format!("{left}: unexpected argument")),
            // A word left over is an error whatever its value.
            _ => TestOutcome::Error("unexpected argument".into()),
        },
        Err(Stop::Error(e)) => TestOutcome::Error(e),
        Err(Stop::Unknown) => TestOutcome::Unknown,
    }
}

enum Stop {
    Error(String),
    /// Whether this is an error depends on a value only the run knows (an
    /// integer comparison of such a value).
    Unknown,
}

struct Parser<'a, 'b, 'c> {
    t: &'a [TestArg<'b>],
    pos: usize,
    file_test: &'c mut dyn FnMut(&str, &str) -> Option<bool>,
}

type R = Result<Option<bool>, Stop>;

impl Parser<'_, '_, '_> {
    /// Whether the token `k` ahead is exactly `s` (a `Word` or `Dash` is no
    /// operator).
    fn is(&self, k: usize, s: &str) -> bool {
        matches!(self.t.get(self.pos + k), Some(TestArg::Known(v)) if *v == s)
    }

    /// The token `k` ahead as an operator candidate: its text, a stand-in
    /// with the same shape for a `Dash`, or None for a `Word`.
    fn op(&self, k: usize) -> Option<&str> {
        match self.t.get(self.pos + k) {
            Some(TestArg::Known(v)) => Some(v),
            // Stand-ins with the same shape: unsupported operators.
            Some(TestArg::Dash { short: true, .. }) => Some("-?"),
            Some(TestArg::Dash { short: false, .. }) => Some("-??"),
            _ => None,
        }
    }

    fn rem(&self) -> usize {
        self.t.len() - self.pos
    }

    fn or(&mut self) -> R {
        let mut v = self.and()?;
        while self.is(0, "-o") {
            self.pos += 1;
            let r = self.and()?;
            v = match (v, r) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            };
        }
        Ok(v)
    }

    fn and(&mut self) -> R {
        let mut v = self.not()?;
        while self.is(0, "-a") {
            self.pos += 1;
            let r = self.not()?;
            v = match (v, r) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            };
        }
        Ok(v)
    }

    fn not(&mut self) -> R {
        if self.rem() > 1 && self.is(0, "!") {
            self.pos += 1;
            return Ok(self.not()?.map(|b| !b));
        }
        self.primary()
    }

    fn primary(&mut self) -> R {
        let Some(&tok) = self.t.get(self.pos) else {
            return Err(Stop::Error("missing argument".into()));
        };
        if self.rem() > 1 && self.is(0, "(") {
            self.pos += 1;
            let v = self.or()?;
            if !self.is(0, ")") {
                return Err(Stop::Error("expected ')'".into()));
            }
            self.pos += 1;
            return Ok(v);
        }
        let rem = self.rem();
        if rem >= 3
            && let Some(op) = self.op(1)
            && (op.starts_with('-') || TEST_BINARY.contains(&op))
        {
            let op = op.to_string();
            if TEST_BINARY.contains(&op.as_str()) {
                let rhs = self.t[self.pos + 2];
                self.pos += 3;
                return self.binary(tok, &op, rhs);
            }
            if !matches!(op.as_str(), "-a" | "-o") {
                return Err(Stop::Error(format!(
                    "unsupported operator '{op}'; supported: {}",
                    supported_ops()
                )));
            }
        }
        if rem >= 2
            && let Some(op) = self.op(0)
            && op.starts_with('-')
            && op.len() == 2
            && !matches!(op, "-a" | "-o")
        {
            let op = op.to_string();
            if TEST_UNARY.contains(&op.as_str()) {
                let arg = self.t[self.pos + 1];
                self.pos += 2;
                return Ok(self.unary(&op, arg));
            }
            return Err(Stop::Error(format!(
                "unsupported operator '{op}'; supported: {}",
                supported_ops()
            )));
        }
        self.pos += 1;
        Ok(Some(match tok {
            TestArg::Known(v) => !v.is_empty(),
            TestArg::Word { .. } | TestArg::Dash { .. } => true,
        }))
    }

    fn unary(&mut self, op: &str, arg: TestArg<'_>) -> Option<bool> {
        match (op, arg) {
            ("-z", TestArg::Known(v)) => Some(v.is_empty()),
            ("-n", TestArg::Known(v)) => Some(!v.is_empty()),
            // An empty path names no file.
            (_, TestArg::Known("")) => Some(false),
            (_, TestArg::Known(path)) => (self.file_test)(op, path),
            // The other kinds are never empty.
            ("-z", _) => Some(false),
            ("-n", _) => Some(true),
            _ => None,
        }
    }

    /// One side of an integer comparison: its value, an error, or unknown.
    fn integer(v: TestArg<'_>) -> Result<i64, Stop> {
        match v {
            TestArg::Known(s) => s
                .trim()
                .parse()
                .map_err(|_| Stop::Error(format!("{s}: integer expression expected"))),
            other if !may_be_integer(other.prefix().0) => {
                Err(Stop::Error("integer expression expected".into()))
            }
            _ => Err(Stop::Unknown),
        }
    }

    fn binary(&mut self, l: TestArg<'_>, op: &str, r: TestArg<'_>) -> R {
        if op.starts_with('-') {
            // The host reads the left side first; an error on either side is
            // an error whatever the other is.
            let (a, b) = match (Self::integer(l), Self::integer(r)) {
                (Ok(a), Ok(b)) => (a, b),
                (Err(Stop::Error(e)), _) | (_, Err(Stop::Error(e))) => return Err(Stop::Error(e)),
                _ => return Err(Stop::Unknown),
            };
            return Ok(Some(match op {
                "-eq" => a == b,
                "-ne" => a != b,
                "-lt" => a < b,
                "-le" => a <= b,
                "-gt" => a > b,
                _ => a >= b,
            }));
        }
        let Some(ord) = compare(l, r) else {
            // Unordered, but maybe certainly unequal.
            return Ok(match op {
                "=" | "==" if unequal(l, r) => Some(false),
                "!=" if unequal(l, r) => Some(true),
                _ => None,
            });
        };
        Ok(Some(match op {
            "=" | "==" => ord == Ordering::Equal,
            "!=" => ord != Ordering::Equal,
            "<" => ord == Ordering::Less,
            _ => ord == Ordering::Greater,
        }))
    }
}

/// Whether a pathname-expansion pattern holds anything but literal
/// characters: an active `*` or `?`, or an active `[` that opens a closed
/// bracket expression. Each element is (character, active); active marks
/// unquoted pattern text. The closing `]` must be active and must not be the
/// first member (after an active `!` or `^`); a `[:name:]` inside is skipped
/// whole. The host decides whether to glob a field with this function, and
/// the check stage decides with it whether a word may glob; the host's
/// matcher parses brackets the same way (`has_pattern_agrees_with_the_matcher`
/// in kapsel-host keeps the two equal).
pub fn has_pattern(p: &[(char, bool)]) -> bool {
    (0..p.len()).any(|i| match p[i] {
        ('*', true) | ('?', true) => true,
        ('[', true) => bracket_closes(p, i),
        _ => false,
    })
}

fn bracket_closes(p: &[(char, bool)], at: usize) -> bool {
    let mut i = at + 1;
    if matches!(p.get(i), Some(&('!', true)) | Some(&('^', true))) {
        i += 1;
    }
    let start = i;
    let mut j = start;
    while j < p.len() {
        if p[j] == ('[', true) && p.get(j + 1).map(|x| x.0) == Some(':') {
            let close =
                (j + 2..p.len().saturating_sub(1)).find(|&m| p[m].0 == ':' && p[m + 1].0 == ']');
            if let Some(close) = close {
                j = close + 2;
                continue;
            }
        }
        if p[j] == (']', true) && j > start {
            return true;
        }
        j += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(a: &[&str]) -> TestOutcome {
        let v: Vec<TestArg> = a.iter().map(|s| TestArg::Known(s)).collect();
        eval_test(&v, false, &mut |_, _| None)
    }

    fn ev(a: &[TestArg]) -> TestOutcome {
        eval_test(a, false, &mut |_, _| None)
    }

    #[test]
    fn exit_status_matches_the_host_parse() {
        for (s, v) in [
            ("0", Some(0)),
            ("+0", Some(0)),
            ("-0", Some(0)),
            (" 0", Some(0)),
            ("-256", Some(0)),
            ("256", Some(0)),
            ("+65", Some(65)),
            ("-191", Some(65)),
            (" 78", Some(78)),
            ("x", None),
            ("", None),
        ] {
            assert_eq!(exit_status(s), v, "{s:?}");
        }
    }

    #[test]
    fn test_grammar_by_example() {
        use TestOutcome::*;
        assert_eq!(known(&[]), False);
        assert_eq!(known(&["x", "-o", "y"]), True);
        assert_eq!(known(&["x", "-a", ""]), False);
        assert_eq!(known(&["(", "x", ")"]), True);
        assert_eq!(known(&["a", "<", "b"]), True);
        assert_eq!(known(&["x", "-gt", "1"]).status(), Some(2));
        assert_eq!(known(&["-e", "a"]), Unknown);
        assert_eq!(known(&["-e", "a", "-o", "x"]), True);
        // An empty path names no file (B5, third review).
        for op in ["-e", "-f", "-d", "-r", "-w", "-x", "-s", "-L", "-h"] {
            assert_eq!(known(&[op, ""]), False, "{op}");
        }
        let w = TestArg::Word { lead: "", id: None };
        assert_eq!(ev(&[w]), True);
        assert_eq!(ev(&[TestArg::Known("-n"), w]), True);
        assert_eq!(ev(&[w, TestArg::Known("="), TestArg::Known("x")]), Unknown);
    }

    /// Comparisons decided by the known leading text, and by identity.
    #[test]
    fn comparisons_by_lead_and_identity() {
        use TestOutcome::*;
        let x = TestArg::Word {
            lead: "x",
            id: None,
        };
        let a = TestArg::Word {
            lead: "a",
            id: None,
        };
        let k = TestArg::Known;
        assert_eq!(ev(&[x, k("!="), k("y")]), True);
        assert_eq!(ev(&[x, k("="), k("y")]), False);
        assert_eq!(ev(&[x, k(">"), k("a")]), True);
        assert_eq!(ev(&[a, k("<"), k("b")]), True);
        // "x..." against "x": may be equal.
        assert_eq!(ev(&[x, k("="), k("x")]), Unknown);
        // "x" against "xy...": shorter, so less and unequal.
        let xy = TestArg::Word {
            lead: "xy",
            id: None,
        };
        assert_eq!(ev(&[k("x"), k("<"), xy]), True);
        let same = TestArg::Word {
            lead: "",
            id: Some(1),
        };
        assert_eq!(ev(&[same, k("="), same]), True);
        // A word of one kind never equals an operator or a word of the other.
        let dash = TestArg::Dash {
            short: true,
            lead: "",
            id: None,
        };
        assert_eq!(ev(&[dash, k("!="), k("-o")]), True);
        assert_eq!(ev(&[dash, k("="), x]), False);
        assert_eq!(ev(&[x, k("="), k("(")]), False);
        assert_eq!(ev(&[dash, k("="), k("-q")]), Unknown);
        // Integer comparisons: a lead that can never be a number is an error.
        assert_eq!(ev(&[x, k("-eq"), k("1")]).status(), Some(2));
        let one = TestArg::Word {
            lead: "1",
            id: None,
        };
        assert_eq!(ev(&[one, k("-eq"), k("1")]), Unknown);
        assert!(may_be_integer(" +1"));
        assert!(may_be_integer("12 "));
        assert!(!may_be_integer("1 2"));
        assert!(!may_be_integer("x"));
        assert!(!may_be_integer("1x"));
    }

    #[test]
    fn seq_and_sleep_operands() {
        assert_eq!(seq_range(&["1", "0"]), Ok((1.0, 1.0, 0.0)));
        assert_eq!(seq_range(&["0"]), Ok((1.0, 1.0, 0.0)));
        assert!(seq_past_end(1.0, 1.0, 0.0));
        assert!(!seq_past_end(1.0, 1.0, 1.0));
        assert_eq!(seq_range(&[]), Err(SeqError::Missing));
        assert_eq!(seq_range(&["1", "0", "2"]), Err(SeqError::ZeroIncrement));
        assert_eq!(seq_range(&["x"]), Err(SeqError::Invalid(0)));
        assert_eq!(sleep_seconds(&["0"]), Ok(0.0));
        assert_eq!(sleep_seconds(&["1m", "2s"]), Ok(62.0));
        assert_eq!(sleep_seconds(&["-1"]), Err(Some("-1")));
        assert_eq!(sleep_seconds(&[]), Err(None));
        // A duration std cannot represent is invalid, as in the host.
        assert_eq!(sleep_seconds(&["1e300"]), Err(Some("1e300")));
        assert!(sleep_seconds(&["99999999999999999999d"]).is_err());
        assert!(sleep_seconds(&["1e19", "1e19"]).is_err());
    }

    /// The fourth review: `seq -- 2 1`, `seq -w 1 0`, `seq -s , 1 0` are
    /// empty ranges; the flags are read here, once, for the host and the
    /// check stage.
    #[test]
    fn seq_flags() {
        fn ok<'a>(a: &[&'a str]) -> SeqArgs<'a> {
            seq_args(a).unwrap()
        }
        assert_eq!(ok(&["--", "2", "1"]).nums, ["2", "1"]);
        assert_eq!(ok(&["--", "-s", "1"]).nums, ["-s", "1"]);
        let w = ok(&["-w", "1", "0"]);
        assert!(w.equal);
        assert_eq!(w.nums, ["1", "0"]);
        let s = ok(&["-s", ",", "1", "0"]);
        assert_eq!((s.sep, s.nums.as_slice()), (Some(","), &["1", "0"][..]));
        assert_eq!(ok(&["-s:", "1"]).sep, Some(":"));
        assert_eq!(ok(&["1", "--separator", ":", "2"]).nums, ["1", "2"]);
        assert_eq!(ok(&["-1", "-.5"]).nums, ["-1", "-.5"]);
        assert!(ok(&["--equal-width", "1"]).equal);
        assert_eq!(seq_args(&["-s"]), Err(SeqFlagError::MissingSeparator));
        assert_eq!(
            seq_args(&["-x", "1"]),
            Err(SeqFlagError::Unknown("-x".into()))
        );
        assert_eq!(
            seq_args(&["--separator=,", "1"]),
            Err(SeqFlagError::Unknown("--separator=,".into()))
        );
    }
}
