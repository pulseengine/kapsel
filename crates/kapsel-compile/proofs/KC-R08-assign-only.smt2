; kapsel-compile status-logic obligation KC-R08 assign-only (`X=v` with no command and no redirect)
; fixture: testdata/kapsel/compile/assign_capture.plan.json
; plan digest: plan_digest_hi and plan_digest_lo are the two halves of the sha256 of kapsel_plan::canonical_bytes of the fixture plan
; implementation: 4 paths through the wasm `run` that compile_core emits; specification: 4 paths of the POSIX semantics
; inputs: cK_I = result of the I-th run of host call site K, nK_I = expand-list count; each site runs at most 3 times
; unsat: no host results make the two traces (call, expand-list, set-status, scope-push, scope-pop, return) differ
(set-logic QF_BV)
(declare-const plan_digest_hi (_ BitVec 128))
(declare-const plan_digest_lo (_ BitVec 128))
(declare-const c0_0 (_ BitVec 32))
(declare-const c1_0 (_ BitVec 32))
(assert (= plan_digest_hi #xa09546fdd10e3dfadb371846dba9a803))
(assert (= plan_digest_lo #x6da69c943dcb8e9815a13d93b9e4a975))
(assert (or
  (and
  (not (bvult c0_0 (_ bv256 32)))
  (not (bvult c1_0 (_ bv256 32)))
  (not (bvult c0_0 (_ bv256 32)))
  (not (bvult c1_0 (_ bv256 32)))
  (or
  (not (= (bvsub c0_0 (_ bv256 32)) (bvsub c0_0 (_ bv256 32))))
  (not (= (bvsub c1_0 (_ bv256 32)) (bvsub c1_0 (_ bv256 32))))))
  (and
  (not (bvult c0_0 (_ bv256 32)))
  (not (bvult c1_0 (_ bv256 32)))
  (not (bvult c0_0 (_ bv256 32)))
  (bvult c1_0 (_ bv256 32)))
  (and
  (not (bvult c0_0 (_ bv256 32)))
  (not (bvult c1_0 (_ bv256 32)))
  (bvult c0_0 (_ bv256 32))
  (not (bvult c1_0 (_ bv256 32))))
  (and
  (not (bvult c0_0 (_ bv256 32)))
  (not (bvult c1_0 (_ bv256 32)))
  (bvult c0_0 (_ bv256 32))
  (bvult c1_0 (_ bv256 32)))
  (and
  (not (bvult c0_0 (_ bv256 32)))
  (bvult c1_0 (_ bv256 32))
  (not (bvult c0_0 (_ bv256 32)))
  (not (bvult c1_0 (_ bv256 32))))
  (and
  (not (bvult c0_0 (_ bv256 32)))
  (bvult c1_0 (_ bv256 32))
  (not (bvult c0_0 (_ bv256 32)))
  (bvult c1_0 (_ bv256 32))
  (or
  (not (= (bvsub c0_0 (_ bv256 32)) (bvsub c0_0 (_ bv256 32))))
  (not (= c1_0 c1_0))
  (not (= c1_0 c1_0))))
  (and
  (not (bvult c0_0 (_ bv256 32)))
  (bvult c1_0 (_ bv256 32))
  (bvult c0_0 (_ bv256 32))
  (not (bvult c1_0 (_ bv256 32))))
  (and
  (not (bvult c0_0 (_ bv256 32)))
  (bvult c1_0 (_ bv256 32))
  (bvult c0_0 (_ bv256 32))
  (bvult c1_0 (_ bv256 32)))
  (and
  (bvult c0_0 (_ bv256 32))
  (not (bvult c1_0 (_ bv256 32)))
  (not (bvult c0_0 (_ bv256 32)))
  (not (bvult c1_0 (_ bv256 32))))
  (and
  (bvult c0_0 (_ bv256 32))
  (not (bvult c1_0 (_ bv256 32)))
  (not (bvult c0_0 (_ bv256 32)))
  (bvult c1_0 (_ bv256 32)))
  (and
  (bvult c0_0 (_ bv256 32))
  (not (bvult c1_0 (_ bv256 32)))
  (bvult c0_0 (_ bv256 32))
  (not (bvult c1_0 (_ bv256 32)))
  (or
  (not (= c0_0 c0_0))
  (not (= c0_0 c0_0))
  (not (= (bvsub c1_0 (_ bv256 32)) (bvsub c1_0 (_ bv256 32))))))
  (and
  (bvult c0_0 (_ bv256 32))
  (not (bvult c1_0 (_ bv256 32)))
  (bvult c0_0 (_ bv256 32))
  (bvult c1_0 (_ bv256 32)))
  (and
  (bvult c0_0 (_ bv256 32))
  (bvult c1_0 (_ bv256 32))
  (not (bvult c0_0 (_ bv256 32)))
  (not (bvult c1_0 (_ bv256 32))))
  (and
  (bvult c0_0 (_ bv256 32))
  (bvult c1_0 (_ bv256 32))
  (not (bvult c0_0 (_ bv256 32)))
  (bvult c1_0 (_ bv256 32)))
  (and
  (bvult c0_0 (_ bv256 32))
  (bvult c1_0 (_ bv256 32))
  (bvult c0_0 (_ bv256 32))
  (not (bvult c1_0 (_ bv256 32))))
  (and
  (bvult c0_0 (_ bv256 32))
  (bvult c1_0 (_ bv256 32))
  (bvult c0_0 (_ bv256 32))
  (bvult c1_0 (_ bv256 32))
  (or
  (not (= c0_0 c0_0))
  (not (= c0_0 c0_0))
  (not (= c1_0 c1_0))
  (not (= c1_0 c1_0))))))
(check-sat)
