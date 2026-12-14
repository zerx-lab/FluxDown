// 在内存中替换真实规格里的常量，要求 Lean 给出反例。语法错、超时都算失败。
const prelude = `
open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
noncomputable section

def mutate (spec target replacement result : Lean.Name) : CommandElabM Unit := do
  let .defnInfo contract ← getConstInfo spec | throwError "expected contract"
  let value := contract.value.replace fun e =>
    if e.isConstOf target then some (mkConst replacement) else none
  if value == contract.value then throwError "unused mutation {target}"
  liftCoreM <| addDecl (.defnDecl { contract with «name» := result, «value» := value, all := [result] })
`;

const delivery = `
open fluxdown_protocol event

def wrongStatus (s : I32) : RustM Bool := .ok (s != 4#i32)
run_cmd mutate \`Delivery.Spec.runtime_retained_spec \`fluxdown_protocol.event.runtime_retained \`wrongStatus \`WrongStatus
example : ¬ WrongStatus := by
  intro h
  have e := h 3#i32
  simp [wrongStatus] at e

def wrongFrame (same : Bool) (cursor seq prev : U64) : RustM FrameVerdict :=
  if same && cursor == seq && prev ≤ cursor then .ok .Accept else classify_frame same cursor seq prev
run_cmd mutate \`Delivery.Spec.frame_spec \`fluxdown_protocol.event.classify_frame \`wrongFrame \`AcceptDuplicate
example : ¬ AcceptDuplicate := by
  intro h
  have e := (h true 1#u64 1#u64 0#u64).2.1.mpr ⟨rfl, le_refl _⟩
  simp [wrongFrame] at e

theorem trivialProof (s : I32) : runtime_retained s = runtime_retained s := rfl
theorem restrictedProof (s : I32) (_ : s ≠ 3#i32) :
    runtime_retained s = .ok (if s = 3#i32 then false else true) := Delivery.runtime_retained_spec s
-- 此公理仅在隔离的负例中出现。即使命题类型完全正确，也必须拒绝这种证明。
axiom unsupported : Delivery.Spec.runtime_retained_spec
theorem assumedProof : Delivery.Spec.runtime_retained_spec := unsupported
run_cmd do
  for (candidate, reason) in [(\`trivialProof, "contract mismatch"), (\`restrictedProof, "contract mismatch"),
      (\`removedProof, "missing theorem"), (\`assumedProof, "unapproved axiom")] do
    let rejected ← try
      checkContract \`Delivery.Spec.runtime_retained_spec candidate
      pure false
    catch ex =>
      unless (← ex.toMessageData.toString).contains reason do throw ex
      pure true
    unless rejected do throwError "invalid theorem passed: {candidate}"
`;

const engine = `
open fluxdown_engine segment_coordinator

def excessiveBudget (p f t : Bool) : RustM U32 := do
  let limit ← segment_retry_budget p f t
  limit + 1#u32
run_cmd mutate \`Engine.Spec.retry_spec \`fluxdown_engine.segment_coordinator.segment_retry_budget \`excessiveBudget \`ExtraRetry
example : ¬ ExtraRetry := by
  intro h
  have e := h true false false false false
  have step : 2#u32 + 1#u32 = RustM.ok 3#u32 := by rfl
  simp [sys_fast_release, excessiveBudget, segment_retry_budget, PINNED_NODE_MAX_RETRIES, step] at e

def panicOnSmall (total size : U64) : RustM Bool :=
  if total < size then .fail .panic else ed2k.hash.is_single_block total size
run_cmd mutate \`Engine.Spec.single_block_spec \`fluxdown_engine.ed2k.hash.is_single_block \`panicOnSmall \`PanicBranch
example : ¬ PanicBranch := by
  intro h
  have e := h 0#u64 1#u64
  simp [panicOnSmall] at e

def uncheckedEnd (i total size : U64) : RustM (U64 × U64) := do
  let start ← core.num.U64.saturating_mul i size
  let stop ← start + size
  core.U64.Insts.CoreCmpOrd.min start total >>= fun l => do
    let r ← core.U64.Insts.CoreCmpOrd.min stop total
    .ok (l, r)
run_cmd mutate \`Engine.Spec.span_spec \`fluxdown_engine.ed2k.hash.part_span \`uncheckedEnd \`Overflow
example : ¬ Overflow := by
  intro h
  obtain ⟨l, r, e, _⟩ := h 18446744073709551615#u64 10#u64 1#u64
  have overflow : 18446744073709551615#u64 + 1#u64 = RustM.fail .panic := by rfl
  have start : core.num.U64.saturating_mul 18446744073709551615#u64 1#u64 =
      RustM.ok 18446744073709551615#u64 := by
    simp [core.num.U64.saturating_mul, rust_primitives.arithmetic.saturating_mul_u64]
    unfold usaturating_mul
    rw [UScalar.max_def]
    rfl
  simp [uncheckedEnd, start, overflow] at e
`;

export function mutations(mod: string) {
  if (mod === "Delivery") return prelude + delivery;
  if (mod === "Engine") return prelude + engine;
  throw Error(`${mod} 缺少变异用例`);
}
