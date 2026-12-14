import Engine.Spec.Ramp
import Engine.Verification.Scalar

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine segment_coordinator

namespace Engine

open Verification.Scalar

theorem freeze_spec (used : U32) :
    freeze_verdict_next_state used = .ok
      (if used.val < 6 then .Soft 0#u32 15#u32 0#u32 else .Hard) := by
  simp [freeze_verdict_next_state, RAMP_SOFT_PROBE_TASK_BUDGET, RAMP_SOFT_PROBE_COOLDOWN_TICKS]
  split_ifs <;> first | rfl | omega

theorem shrink_spec (state : FreezeState) (used : U32) :
    sustained_shrink_next_state state used = .ok
      (match state with
       | .Active => if used.val < 6 then .Soft 0#u32 15#u32 0#u32 else .Hard
       | _ => .Hard) := by
  cases state <;> simp [sustained_shrink_next_state, freeze_verdict_next_state,
    RAMP_SOFT_PROBE_TASK_BUDGET, RAMP_SOFT_PROBE_COOLDOWN_TICKS]
  split_ifs <;> first | rfl | omega

theorem probe_spec (v : RampVerdict) (attempts cooldown : U32) :
    match v with
    | .Improved => soft_probe_eval_transition v attempts cooldown = .ok (.Active, false)
    | .Collapse => soft_probe_eval_transition v attempts cooldown = .ok (.Hard, true)
    | .Freeze => if attempts.val = 0 then
        ∃ wait, soft_probe_eval_transition v attempts cooldown = .ok (.Soft 0#u32 wait 1#u32, true) ∧
          wait.val = min (2^32 - 1) (2 * cooldown.val)
      else soft_probe_eval_transition v attempts cooldown = .ok (.Hard, true) := by
  cases v <;> simp [soft_probe_eval_transition, RAMP_SOFT_PROBE_MAX_ATTEMPTS,
    core.num.U32.saturating_add, rust_primitives.arithmetic.saturating_add_u32,
    core.num.U32.saturating_mul, rust_primitives.arithmetic.saturating_mul_u32,
    add_val]
  split_ifs <;> simp_all [mul_val, Nat.mul_comm]
  all_goals try omega
  apply UScalar.eq_of_val_eq
  simp_all [add_val]

theorem eligibility_spec (s : FreezeState) (tail ranged serial sensitive : Bool)
    (strikes : U32) (alive allowed cap : Usize) (used : U32) :
    ∃ ready, soft_probe_ready s tail ranged serial sensitive strikes alive allowed cap used = .ok ready ∧
      (ready = true ↔
        (match s with
         | .Soft ticks wait attempts => wait.val ≤ ticks.val ∧ attempts.val < 2
         | _ => False) ∧
        tail = false ∧ ranged = true ∧ serial = false ∧ sensitive = false ∧
        strikes.val = 0 ∧ allowed.val ≤ alive.val ∧ allowed.val < cap.val ∧ used.val < 6) := by
  cases s <;> simp [soft_probe_ready, RAMP_SOFT_PROBE_TASK_BUDGET, RAMP_SOFT_PROBE_MAX_ATTEMPTS]
  split_ifs <;> simp_all
  omega

end Engine
