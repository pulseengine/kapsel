//! Grants from zwinger (REQ-KS-023, DD-KS-007).
//!
//! Under zwinger, the session's grants are the plan zwinger enforces, passed
//! in `ZWINGER_GRANTS` as JSON with schema `zwinger.grants.v1`:
//!
//! ```json
//! {"schema":"zwinger.grants.v1","read":["/usr"],"write":["/home/me/repo"],
//!  "deny_read":["/home/me/repo/.env"],"deny_write":[],"noexec":[],"exec":[]}
//! ```
//!
//! Strict mode is on when `ZWINGER_PROFILE` or `ZWINGER_GRANTS` is set at
//! all (an empty value included). Then the grants come from
//! `ZWINGER_GRANTS` alone, and anything missing, unknown or malformed is a
//! grants error (exit 78): kapsel never falls back to the current directory.

use std::path::PathBuf;

use serde::Deserialize;

/// The schema name kapsel reads. Any other is refused.
pub const SCHEMA: &str = "zwinger.grants.v1";

/// The parsed plan. Every path is absolute.
#[derive(Debug, Default, PartialEq)]
pub struct ZwGrants {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub deny_write: Vec<PathBuf>,
    /// Accepted and not used: kapsel executes no file, so there is nothing
    /// for `noexec` to stop.
    pub noexec: Vec<PathBuf>,
}

/// The JSON object as zwinger writes it. Every key is required; an unknown
/// key or a key given twice is refused by the derived deserializer
/// (`deny_unknown_fields`, and serde's duplicate-field error).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    schema: String,
    read: Vec<String>,
    write: Vec<String>,
    deny_read: Vec<String>,
    deny_write: Vec<String>,
    noexec: Vec<String>,
    exec: Vec<String>,
}

/// True when kapsel runs under zwinger: `ZWINGER_PROFILE` or
/// `ZWINGER_GRANTS` is in the environment, whatever its value.
pub fn strict() -> bool {
    std::env::var_os("ZWINGER_PROFILE").is_some() || std::env::var_os("ZWINGER_GRANTS").is_some()
}

/// Reads and parses `ZWINGER_GRANTS`. The error is the text after
/// `kapsel: ZWINGER_GRANTS: `.
pub fn from_env() -> Result<ZwGrants, String> {
    match std::env::var_os("ZWINGER_GRANTS") {
        None => Err(
            "not set, but ZWINGER_PROFILE is: kapsel runs under zwinger and takes its \
                     grants from ZWINGER_GRANTS only"
                .to_string(),
        ),
        Some(v) => match v.into_string() {
            Ok(s) => parse(&s),
            Err(_) => Err("not valid UTF-8".to_string()),
        },
    }
}

/// Parses a `zwinger.grants.v1` document.
pub fn parse(text: &str) -> Result<ZwGrants, String> {
    if text.trim().is_empty() {
        return Err("empty".to_string());
    }
    // The schema is checked first, so a later version with other keys is
    // reported as an unknown schema rather than an unknown key.
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let Some(obj) = v.as_object() else {
        return Err("not a JSON object".to_string());
    };
    match obj.get("schema") {
        None => return Err("missing key `schema`".to_string()),
        Some(serde_json::Value::String(s)) if s == SCHEMA => {}
        Some(serde_json::Value::String(s)) => {
            return Err(format!("unknown schema `{s}` (kapsel reads `{SCHEMA}`)"));
        }
        Some(_) => return Err("`schema` is not a string".to_string()),
    }
    // Parsed again from the text, not from `v`: a `Value` keeps only the
    // last of two equal keys, the derived struct refuses the second.
    let raw: Raw = serde_json::from_str(text).map_err(|e| format!("{e}"))?;
    debug_assert_eq!(raw.schema, SCHEMA);
    if !raw.exec.is_empty() {
        return Err(
            "`exec` is not empty: kapsel runs no native tools before v0.5, so it cannot honour \
             an exec allowlist"
                .to_string(),
        );
    }
    let paths = |key: &str, v: Vec<String>| -> Result<Vec<PathBuf>, String> {
        v.into_iter()
            .map(|p| {
                if normal_absolute(&p) {
                    Ok(PathBuf::from(p))
                } else {
                    Err(format!(
                        "`{key}` entry {} is not an absolute path without `.`, `..`, `//` \
                         or a trailing `/`",
                        serde_json::Value::String(p)
                    ))
                }
            })
            .collect()
    };
    Ok(ZwGrants {
        read: paths("read", raw.read)?,
        write: paths("write", raw.write)?,
        deny_read: paths("deny_read", raw.deny_read)?,
        deny_write: paths("deny_write", raw.deny_write)?,
        noexec: paths("noexec", raw.noexec)?,
    })
}

/// True when `p` is spelled as zwinger writes a resolved path: `/` itself,
/// or `/` followed by names separated by single slashes, with no `.` or
/// `..` name, no empty name (`//`), no trailing `/` and no NUL. Judged on
/// the raw string: `Path::components` would drop `.` and `//`.
fn normal_absolute(p: &str) -> bool {
    if p == "/" {
        return true;
    }
    let Some(rest) = p.strip_prefix('/') else {
        return false;
    };
    !p.contains('\0')
        && rest
            .split('/')
            .all(|n| !n.is_empty() && n != "." && n != "..")
}

#[cfg(test)]
mod path_tests {
    use super::normal_absolute;

    #[test]
    fn only_normal_absolute_spellings_are_accepted() {
        for p in [
            "/",
            "/usr",
            "/home/me/repo",
            "/a/.b",
            "/a/b..c",
            "/a/...",
            "/a b/c",
        ] {
            assert!(normal_absolute(p), "{p}");
        }
        for p in [
            "", "usr", "./usr", "/a/./b", "/a/b/.", "/.", "/a/../b", "/a/b/..", "/..", "/a//b",
            "//a", "//", "/a/b/", "/a\0b",
        ] {
            assert!(!normal_absolute(p), "{p:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = r#"{"schema":"zwinger.grants.v1","read":["/usr"],"write":["/w"],
        "deny_read":["/w/.env"],"deny_write":[],"noexec":["/w"],"exec":[]}"#;

    #[test]
    fn parses_the_documented_example() {
        let g = parse(OK).unwrap();
        assert_eq!(g.read, vec![PathBuf::from("/usr")]);
        assert_eq!(g.write, vec![PathBuf::from("/w")]);
        assert_eq!(g.deny_read, vec![PathBuf::from("/w/.env")]);
        assert_eq!(g.noexec, vec![PathBuf::from("/w")]);
    }

    #[test]
    fn refuses_every_malformed_plan() {
        let cases = [
            ("", "empty"),
            ("  ", "empty"),
            ("{", "not valid JSON"),
            ("[]", "not a JSON object"),
            (r#"{"read":[]}"#, "missing key `schema`"),
            (r#"{"schema":1}"#, "`schema` is not a string"),
            (r#"{"schema":"zwinger.grants.v2"}"#, "unknown schema"),
            (
                r#"{"schema":"zwinger.grants.v1","read":[],"write":[],"deny_read":[],"deny_write":[],"noexec":[]}"#,
                "missing field `exec`",
            ),
            (
                r#"{"schema":"zwinger.grants.v1","read":[],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":[],"list":[]}"#,
                "unknown field `list`",
            ),
            (
                r#"{"schema":"zwinger.grants.v1","read":[],"read":["/"],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":[]}"#,
                "duplicate field `read`",
            ),
            (
                r#"{"schema":"zwinger.grants.v1","read":["rel"],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":[]}"#,
                "not an absolute path",
            ),
            (
                r#"{"schema":"zwinger.grants.v1","read":["/a/../etc"],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":[]}"#,
                "not an absolute path",
            ),
            (
                r#"{"schema":"zwinger.grants.v1","read":[1],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":[]}"#,
                "invalid type",
            ),
            (
                r#"{"schema":"zwinger.grants.v1","read":[],"write":[],"deny_read":[],"deny_write":[],"noexec":[],"exec":["/bin/sh"]}"#,
                "v0.5",
            ),
        ];
        for (text, want) in cases {
            let e = parse(text).expect_err(text);
            assert!(e.contains(want), "{text}: {e}");
        }
    }
}
