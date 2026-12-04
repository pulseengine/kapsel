//! Checks a proof certificate against a plan (kapsel#154):
//!
//! ```sh
//! cargo run -p kapsel-compile --example check-cert-plan -- <name>.cert.json <plan.json>
//! ```
//!
//! Re-checks the `ordeal-cert/v5` bundle with ordeal's trusted checker,
//! requires the verdict `unsat`, reads the plan digest the certified echo
//! asserts (`plan_digest_hi`, `plan_digest_lo`) and compares it with the
//! sha256 of `kapsel_plan::canonical_bytes` of the plan. Exit 0: the
//! certificate is about this plan; 1: it is not, or does not re-check;
//! 64: bad usage or unreadable input.
//!
//! This ties a certificate to a plan, not to the obligation: exit 0 does not
//! say the certified query is the right obligation for the plan. That comes
//! from the proof test or `ordeal echo-check` against the query committed at
//! the tag; see "Checking a certificate against a plan" in
//! `crates/kapsel-compile/proofs/README.md`.

#[path = "../tests/common/cert_plan.rs"]
mod cert_plan;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [cert, plan] = args.as_slice() else {
        eprintln!("usage: check-cert-plan <cert.json> <plan.json>");
        return ExitCode::from(64);
    };
    let read = |p: &str| {
        std::fs::read_to_string(p).map_err(|e| {
            eprintln!("check-cert-plan: {p}: {e}");
            ExitCode::from(64)
        })
    };
    let (bundle, plan_text) = match (read(cert), read(plan)) {
        (Ok(b), Ok(p)) => (b, p),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    let plan: kapsel_plan::Plan = match serde_json::from_str(&plan_text) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("check-cert-plan: {plan}: not a kapsel plan: {e}");
            return ExitCode::from(64);
        }
    };
    match cert_plan::check_cert_plan(&bundle, &plan) {
        Ok(()) => {
            println!(
                "{cert}: unsat, re-checked, binds plan digest {}",
                cert_plan::hex(&kapsel_plan::plan_digest(&plan))
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{cert}: {e}");
            ExitCode::from(1)
        }
    }
}
