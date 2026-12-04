//! A proof certificate checked against a plan (kapsel#154).
//!
//! Each status-logic query under `proofs/` declares two 128-bit constants,
//! `plan_digest_hi` and `plan_digest_lo`, and asserts each equal to one half
//! of `kapsel_plan::plan_digest` of its fixture plan. The assertions are part
//! of the query, so the certified echo of an `ordeal-cert/v5` bundle carries
//! them. Shared by `tests/proofs.rs` and `examples/check-cert-plan.rs`.

#![allow(dead_code)]

use kapsel_plan::{Plan, plan_digest};

pub const HI: &str = "plan_digest_hi";
pub const LO: &str = "plan_digest_lo";

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The declarations and assertions that bind `digest` in a query.
pub fn digest_declarations() -> String {
    format!("(declare-const {HI} (_ BitVec 128))\n(declare-const {LO} (_ BitVec 128))\n")
}

pub fn digest_assertions(digest: &[u8; 32]) -> String {
    format!(
        "(assert (= {HI} #x{}))\n(assert (= {LO} #x{}))\n",
        hex(&digest[..16]),
        hex(&digest[16..])
    )
}

/// The value `name` is asserted equal to, if `a` is exactly
/// `(= name <128-bit literal>)` (either side).
fn asserted_value(a: &ordeal::BoolTerm, name: &str) -> Option<u128> {
    use ordeal::{BoolTerm, BvTerm};
    let BoolTerm::Eq(l, r) = a else { return None };
    let pick = |v: &BvTerm, c: &BvTerm| match (v, c) {
        (BvTerm::Var { name: n, sort: s1 }, BvTerm::Const { value, sort: s2 })
            if n.trim_matches('|') == name && s1.width == 128 && s2.width == 128 =>
        {
            Some(*value)
        }
        _ => None,
    };
    pick(l, r).or_else(|| pick(r, l))
}

/// The plan digest a query (or a certified echo) asserts: exactly one
/// assertion `(= plan_digest_hi #x..)`, exactly one `(= plan_digest_lo #x..)`,
/// and neither constant used in any other assertion, so the digest constrains
/// nothing the obligation is about.
pub fn digest_in_echo(text: &str) -> Result<[u8; 32], String> {
    let assertions = match ordeal::smtlib::assertions_at_check_sat(text) {
        Ok((Some(a), _)) => a,
        other => return Err(format!("ordeal does not read the echo: {other:?}")),
    };
    let mut hi = Vec::new();
    let mut lo = Vec::new();
    for a in &assertions {
        if let Some(v) = asserted_value(a, HI) {
            hi.push(v);
        } else if let Some(v) = asserted_value(a, LO) {
            lo.push(v);
        } else {
            let shown = format!("{a:?}");
            if [HI, LO].iter().any(|n| shown.contains(&format!("\"{n}\""))) {
                return Err("a plan digest constant is used outside its equality".into());
            }
        }
    }
    match (hi.as_slice(), lo.as_slice()) {
        ([h], [l]) => {
            let mut d = [0u8; 32];
            d[..16].copy_from_slice(&h.to_be_bytes());
            d[16..].copy_from_slice(&l.to_be_bytes());
            Ok(d)
        }
        _ => Err(format!(
            "the query asserts {} plan_digest_hi and {} plan_digest_lo equalities, not one each",
            hi.len(),
            lo.len()
        )),
    }
}

/// Re-checks `bundle` with ordeal's trusted checker (which re-derives the
/// echo), requires the verdict `unsat`, and compares the plan digest the
/// echo asserts with the digest of `plan`.
pub fn check_cert_plan(bundle: &str, plan: &Plan) -> Result<(), String> {
    let b = ordeal::EchoCertificate::from_cert_v5(bundle).map_err(|e| format!("{e:?}"))?;
    b.recheck()
        .map_err(|e| format!("the certificate does not re-check: {e:?}"))?;
    let verdict = b.certificate.subject.verdict();
    if verdict != "unsat" {
        return Err(format!("the certificate's verdict is {verdict}, not unsat"));
    }
    let bound = digest_in_echo(&b.certificate.echo.text)?;
    let want = plan_digest(plan);
    if bound != want {
        return Err(format!(
            "the certificate is about the plan with digest {}, the plan given has digest {}",
            hex(&bound),
            hex(&want)
        ));
    }
    Ok(())
}
