; kapsel-compile status-logic obligation KC-R06 pipeline-negate (`! p`: status = (status == 0))
; fixture: testdata/kapsel/compile/not.plan.json
; plan digest: plan_digest_hi and plan_digest_lo are the two halves of the sha256 of kapsel_plan::canonical_bytes of the fixture plan
; implementation: 2 paths through the wasm `run` that compile_core emits; specification: 2 paths of the POSIX semantics
; inputs: cK_I = result of the I-th run of host call site K, nK_I = expand-list count; each site runs at most 3 times
; unsat: no host results make the two traces (call, expand-list, set-status, scope-push, scope-pop, return) differ
(set-logic QF_BV)
(declare-const plan_digest_hi (_ BitVec 128))
(declare-const plan_digest_lo (_ BitVec 128))
(declare-const c0_0 (_ BitVec 32))
(assert (= plan_digest_hi #x730e2048ee7959d299eadef611200611))
(assert (= plan_digest_lo #x02a58177de72e681b4b8f849840e1c01))
(assert (or
  (and
  (not (bvult c0_0 (_ bv256 32)))
  (not (bvult c0_0 (_ bv256 32)))
  (not (= (bvsub c0_0 (_ bv256 32)) (bvsub c0_0 (_ bv256 32)))))
  (and
  (not (bvult c0_0 (_ bv256 32)))
  (bvult c0_0 (_ bv256 32)))
  (and
  (bvult c0_0 (_ bv256 32))
  (not (bvult c0_0 (_ bv256 32))))
  (and
  (bvult c0_0 (_ bv256 32))
  (bvult c0_0 (_ bv256 32))
  (or
  (not (= (ite (= c0_0 (_ bv0 32)) (_ bv1 32) (_ bv0 32)) (ite (= c0_0 (_ bv0 32)) (_ bv1 32) (_ bv0 32))))
  (not (= (ite (= c0_0 (_ bv0 32)) (_ bv1 32) (_ bv0 32)) (ite (= c0_0 (_ bv0 32)) (_ bv1 32) (_ bv0 32))))))))
(check-sat)
