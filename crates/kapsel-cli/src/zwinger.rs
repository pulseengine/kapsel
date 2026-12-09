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
//!
//! The parser is `kapsel_plan::zwinger::parse`, shared with the browser
//! check bundle (`kapsel-check-web`).

pub use kapsel_plan::zwinger::{ZwGrants, parse};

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
