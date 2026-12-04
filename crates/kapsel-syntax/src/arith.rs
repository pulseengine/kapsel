//! `$(( ))` expressions (POSIX 2.6.4) as dash reads them: signed 64-bit
//! constants (decimal, octal with a leading 0, hex with 0x), names with or
//! without `$`, and the C operators without `++`, `--` and `,`.
//!
//! The parser is precedence climbing. Left-associative chains are loops;
//! only unary operators, parentheses and the right-associative `?:` and
//! assignments recurse, and every expression is limited to
//! [`ARITH_MAX_DEPTH`] levels of tree depth, so no input can make it, or
//! anything that walks the tree, recurse deeply.

use kapsel_ast::{ARITH_MAX_DEPTH, Arith, ArithOp};

/// Why an expression is not accepted, at a byte offset into its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArithError {
    /// Malformed: the message says what was expected.
    Syntax(String, usize),
    /// Well-formed shell, but outside kapsel's subset (`$(...)`, quotes,
    /// parameter operators, special parameters, `++`, `,`).
    Unsupported(String, usize),
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(i64),
    Name(String),
    /// `$name`, `${name}` or `$1`: read like a name, but never assigned to.
    /// sh substitutes its value as text first, so `$x = 1` assigns to the
    /// variable whose name `$x` holds, not to `x`.
    Dollar(String),
    Op(&'static str),
    End,
}

const OPS: &[&str] = &[
    "<<=", ">>=", "<=", ">=", "==", "!=", "&&", "||", "<<", ">>", "*=", "/=", "%=", "+=", "-=",
    "&=", "^=", "|=", "+", "-", "*", "/", "%", "<", ">", "&", "^", "|", "!", "~", "?", ":", "=",
    "(", ")",
];

/// The assignment operators, `=` and the op-assignments.
const ASSIGN_OPS: &[&str] = &[
    "=", "*=", "/=", "%=", "+=", "-=", "<<=", ">>=", "&=", "^=", "|=",
];

fn lex(text: &str) -> Result<Vec<(Tok, usize)>, ArithError> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if matches!(c, b' ' | b'\t' | b'\n') {
            i += 1;
            continue;
        }
        let at = i;
        if c.is_ascii_digit() {
            let (v, n) = number(&text[i..]).map_err(|m| ArithError::Syntax(m, at))?;
            i += n;
            if b.get(i)
                .is_some_and(|d| d.is_ascii_alphanumeric() || *d == b'_')
            {
                return Err(ArithError::Syntax(
                    format!("`{}` is not a number", word_at(text, at)),
                    at,
                ));
            }
            out.push((Tok::Num(v), at));
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let n = name_len(&b[i..]);
            out.push((Tok::Name(text[i..i + n].to_string()), at));
            i += n;
            continue;
        }
        if c == b'$' {
            match b.get(i + 1) {
                Some(d) if d.is_ascii_alphabetic() || *d == b'_' => {
                    let n = name_len(&b[i + 1..]);
                    out.push((Tok::Dollar(text[i + 1..i + 1 + n].to_string()), at));
                    i += 1 + n;
                }
                Some(d) if d.is_ascii_digit() => {
                    out.push((Tok::Dollar(text[i + 1..i + 2].to_string()), at));
                    i += 2;
                }
                Some(b'{') => {
                    let n = name_len(&b[i + 2..]);
                    let first_ok = b
                        .get(i + 2)
                        .is_some_and(|d| d.is_ascii_alphabetic() || *d == b'_');
                    if n == 0 || !first_ok || b.get(i + 2 + n) != Some(&b'}') {
                        return Err(ArithError::Unsupported(
                            "only `$name` and `${name}` are accepted inside `$(( ))`".into(),
                            at,
                        ));
                    }
                    out.push((Tok::Dollar(text[i + 2..i + 2 + n].to_string()), at));
                    i += 3 + n;
                }
                _ => {
                    return Err(ArithError::Unsupported(
                        "only `$name` and `${name}` are accepted inside `$(( ))`".into(),
                        at,
                    ));
                }
            }
            continue;
        }
        if matches!(c, b'\'' | b'"' | b'`' | b'\\') {
            return Err(ArithError::Unsupported(
                "quotes, escapes and backquotes are not accepted inside `$(( ))`".into(),
                at,
            ));
        }
        if text[i..].starts_with("++") || text[i..].starts_with("--") {
            // dash reads `++x` as `+(+x)` and refuses `x++`; kapsel accepts
            // neither spelling, so nobody reads it as an increment.
            return Err(ArithError::Unsupported(
                "`++` and `--` are not accepted inside `$(( ))`; write `x = x + 1`".into(),
                at,
            ));
        }
        if c == b',' {
            return Err(ArithError::Unsupported(
                "the comma operator is not accepted inside `$(( ))`".into(),
                at,
            ));
        }
        match OPS.iter().find(|o| text[i..].starts_with(*o)) {
            Some(o) => {
                out.push((Tok::Op(o), at));
                i += o.len();
            }
            None => {
                let ch = text[i..].chars().next().unwrap_or(' ');
                return Err(ArithError::Syntax(format!("unexpected `{ch}`"), at));
            }
        }
    }
    out.push((Tok::End, text.len()));
    Ok(out)
}

fn name_len(b: &[u8]) -> usize {
    b.iter()
        .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
        .count()
}

fn word_at(text: &str, at: usize) -> &str {
    let n = name_len(&text.as_bytes()[at..]);
    &text[at..at + n.max(1)]
}

/// A constant at the start of `s`: its value and length. Like strtoimax, a
/// value too large for 64 bits is the largest one.
fn number(s: &str) -> Result<(i64, usize), String> {
    let b = s.as_bytes();
    let (radix, start) = if b.len() > 1 && b[0] == b'0' && matches!(b[1], b'x' | b'X') {
        (16, 2)
    } else if b[0] == b'0' {
        (8, 1)
    } else {
        (10, 0)
    };
    let digits = b[start..]
        .iter()
        .take_while(|c| c.is_ascii_hexdigit())
        .count();
    let text = &s[start..start + digits];
    if radix == 16 && digits == 0 {
        return Err(format!("`{}` is not a number", &s[..2]));
    }
    let mut v: u128 = 0;
    let mut len = start;
    for c in text.chars() {
        let d = c.to_digit(16).unwrap_or(99);
        if d >= radix {
            if radix == 10 && !c.is_ascii_digit() {
                break;
            }
            return Err(format!(
                "`{}` is not a number: `{c}` is not a digit in base {radix}",
                &s[..start + text.len()]
            ));
        }
        v = (v * radix as u128 + d as u128).min(i64::MAX as u128 + 1);
        len += 1;
    }
    Ok((v.min(i64::MAX as u128) as i64, len))
}

struct P {
    toks: Vec<(Tok, usize)>,
    pos: usize,
}

/// A parsed subtree and its depth.
type Node = (Arith, usize);

fn deep(at: usize) -> ArithError {
    ArithError::Unsupported(
        format!("the expression is nested more than {ARITH_MAX_DEPTH} levels deep"),
        at,
    )
}

impl P {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].0
    }
    fn at(&self) -> usize {
        self.toks[self.pos].1
    }
    fn op(&self) -> Option<&'static str> {
        match self.peek() {
            Tok::Op(o) => Some(o),
            _ => None,
        }
    }

    fn node(&self, a: Arith, depth: usize) -> Result<Node, ArithError> {
        if depth > ARITH_MAX_DEPTH {
            return Err(deep(self.at()));
        }
        Ok((a, depth))
    }

    /// assignment: NAME op= assignment | conditional
    fn assign(&mut self, level: usize) -> Result<Node, ArithError> {
        if level > ARITH_MAX_DEPTH {
            return Err(deep(self.at()));
        }
        if let (Tok::Dollar(name), Some((Tok::Op(o), _))) =
            (self.peek().clone(), self.toks.get(self.pos + 1))
            && ASSIGN_OPS.contains(o)
        {
            return Err(ArithError::Unsupported(
                format!(
                    "`${name}` cannot be assigned to: assign to the name, as in `{name} {o} ...`"
                ),
                self.at(),
            ));
        }
        if let (Tok::Name(name), Some((Tok::Op(o), _))) =
            (self.peek().clone(), self.toks.get(self.pos + 1))
        {
            let op = match *o {
                "=" => Some(None),
                "*=" => Some(Some(ArithOp::Mul)),
                "/=" => Some(Some(ArithOp::Div)),
                "%=" => Some(Some(ArithOp::Rem)),
                "+=" => Some(Some(ArithOp::Add)),
                "-=" => Some(Some(ArithOp::Sub)),
                "<<=" => Some(Some(ArithOp::Shl)),
                ">>=" => Some(Some(ArithOp::Shr)),
                "&=" => Some(Some(ArithOp::BitAnd)),
                "^=" => Some(Some(ArithOp::BitXor)),
                "|=" => Some(Some(ArithOp::BitOr)),
                _ => None,
            };
            if let Some(op) = op {
                self.pos += 2;
                let (value, d) = self.assign(level + 1)?;
                return self.node(
                    Arith::Assign {
                        name,
                        op,
                        value: Box::new(value),
                    },
                    d + 1,
                );
            }
        }
        self.cond(level)
    }

    /// conditional: binary [? assignment : conditional]
    fn cond(&mut self, level: usize) -> Result<Node, ArithError> {
        let (c, dc) = self.binary(0, level)?;
        if self.op() != Some("?") {
            return Ok((c, dc));
        }
        self.pos += 1;
        let (t, dt) = self.assign(level + 1)?;
        if self.op() != Some(":") {
            return Err(ArithError::Syntax("expected `:`".into(), self.at()));
        }
        self.pos += 1;
        let (o, d_o) = self.cond(level + 1)?;
        self.node(
            Arith::Cond {
                cond: Box::new(c),
                then: Box::new(t),
                other: Box::new(o),
            },
            1 + dc.max(dt).max(d_o),
        )
    }

    /// Left-associative binary operators of precedence `min` and above.
    fn binary(&mut self, min: u8, level: usize) -> Result<Node, ArithError> {
        let (mut lhs, mut dl) = self.unary(level)?;
        while let Some((op, prec)) = self.op().and_then(binop) {
            if prec < min {
                break;
            }
            self.pos += 1;
            let (rhs, dr) = self.binary(prec + 1, level + 1)?;
            let (n, d) = self.node(
                Arith::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                1 + dl.max(dr),
            )?;
            lhs = n;
            dl = d;
        }
        Ok((lhs, dl))
    }

    fn unary(&mut self, level: usize) -> Result<Node, ArithError> {
        if level > ARITH_MAX_DEPTH {
            return Err(deep(self.at()));
        }
        let op = match self.op() {
            Some("-") => Some(ArithOp::Neg),
            Some("+") => Some(ArithOp::Plus),
            Some("!") => Some(ArithOp::Not),
            Some("~") => Some(ArithOp::BitNot),
            _ => None,
        };
        if let Some(op) = op {
            self.pos += 1;
            let (arg, d) = self.unary(level + 1)?;
            return self.node(
                Arith::Unary {
                    op,
                    arg: Box::new(arg),
                },
                d + 1,
            );
        }
        self.primary(level)
    }

    fn primary(&mut self, level: usize) -> Result<Node, ArithError> {
        let at = self.at();
        match self.peek().clone() {
            Tok::Num(value) => {
                self.pos += 1;
                Ok((Arith::Num { value }, 1))
            }
            Tok::Name(name) | Tok::Dollar(name) => {
                self.pos += 1;
                Ok((Arith::Var { name }, 1))
            }
            Tok::Op("(") => {
                self.pos += 1;
                let n = self.assign(level + 1)?;
                if self.op() != Some(")") {
                    return Err(ArithError::Syntax("expected `)`".into(), self.at()));
                }
                self.pos += 1;
                Ok(n)
            }
            Tok::End => Err(ArithError::Syntax(
                "expected a number, a name or `(`".into(),
                at,
            )),
            Tok::Op(o) => Err(ArithError::Syntax(
                format!("expected a number, a name or `(`, found `{o}`"),
                at,
            )),
        }
    }
}

/// A binary operator and its precedence (higher binds tighter).
fn binop(o: &str) -> Option<(ArithOp, u8)> {
    Some(match o {
        "||" => (ArithOp::Or, 1),
        "&&" => (ArithOp::And, 2),
        "|" => (ArithOp::BitOr, 3),
        "^" => (ArithOp::BitXor, 4),
        "&" => (ArithOp::BitAnd, 5),
        "==" => (ArithOp::Eq, 6),
        "!=" => (ArithOp::Ne, 6),
        "<" => (ArithOp::Lt, 7),
        "<=" => (ArithOp::Le, 7),
        ">" => (ArithOp::Gt, 7),
        ">=" => (ArithOp::Ge, 7),
        "<<" => (ArithOp::Shl, 8),
        ">>" => (ArithOp::Shr, 8),
        "+" => (ArithOp::Add, 9),
        "-" => (ArithOp::Sub, 9),
        "*" => (ArithOp::Mul, 10),
        "/" => (ArithOp::Div, 10),
        "%" => (ArithOp::Rem, 10),
        _ => return None,
    })
}

/// Parses the text between `$((` and `))`.
pub fn parse(text: &str) -> Result<Arith, ArithError> {
    let toks = lex(text)?;
    same_name_dollar_and_assign(&toks)?;
    let mut p = P { toks, pos: 0 };
    let (e, _) = p.assign(0)?;
    match p.peek() {
        Tok::End => Ok(e),
        _ => Err(ArithError::Syntax(
            "expected an operator or the end".into(),
            p.at(),
        )),
    }
}

/// sh substitutes `$x` and `${x}` as text when the expression is expanded,
/// before any assignment in it runs, so `(x = 5) + $x` reads the old `x`
/// where a plain `x` would read 5. kapsel evaluates `$x` like `x`, at its
/// place, so an expression that both assigns a name and reads it through
/// `$` is refused.
fn same_name_dollar_and_assign(toks: &[(Tok, usize)]) -> Result<(), ArithError> {
    for (i, (t, _)) in toks.iter().enumerate() {
        let Tok::Name(name) = t else { continue };
        let Some((Tok::Op(o), _)) = toks.get(i + 1) else {
            continue;
        };
        if !ASSIGN_OPS.contains(o) {
            continue;
        }
        if let Some((_, at)) = toks
            .iter()
            .find(|(t, _)| matches!(t, Tok::Dollar(n) if n == name))
        {
            return Err(ArithError::Unsupported(
                format!(
                    "`${name}` is read in an expression that also assigns `{name}`; \
                     sh reads `${name}` before the assignment runs: write `{name}` without `$`"
                ),
                *at,
            ));
        }
    }
    Ok(())
}
