import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine segment_coordinator

namespace Engine.Spec

def repeated_shrink_spec : Prop := ∀ (s : FreezeState) (first second : U32),
  (do
    let next ← sustained_shrink_next_state s first
    sustained_shrink_next_state next second) = RustM.ok .Hard

-- With healthy worker conditions, the initial freeze opens a probe only after
-- 15 elapsed ticks and only while budget remains.
def freeze_probe_cooldown_spec : Prop := ∀ (used elapsed : U32) (alive allowed cap : Usize),
  allowed.val ≤ alive.val → allowed.val < cap.val →
  (do
    let next ← freeze_verdict_next_state used
    let state : FreezeState := match next with
      | .Soft _ wait attempts => .Soft elapsed wait attempts
      | _ => next
    soft_probe_ready state false true false false 0#u32 alive allowed cap used) =
  .ok (decide (15 ≤ elapsed.val ∧ used.val < 6))

-- Elapsed ticks and budget are supplied by the caller. The state transition
-- provides the new cooldown and attempt count to the next admission check.
def probe_recheck_spec : Prop := ∀ (verdict : RampVerdict) (attempts cooldown elapsed used : U32)
    (alive allowed cap : Usize),
  allowed.val ≤ alive.val → allowed.val < cap.val →
  (do
    let (next, rollback) ← soft_probe_eval_transition verdict attempts cooldown
    let state : FreezeState := match next with
      | .Soft _ wait nextAttempts => .Soft elapsed wait nextAttempts
      | _ => next
    let ready ← soft_probe_ready state false true false false 0#u32 alive allowed cap used
    RustM.ok (rollback, ready)) =
  .ok (match verdict with
    | .Improved => (false, false)
    | .Collapse => (true, false)
    | .Freeze => (true, decide (attempts.val = 0 ∧
        min (2^32 - 1) (2 * cooldown.val) ≤ elapsed.val ∧ used.val < 6)))

-- If a second probe runs after the first rollback, its verdict either restores
-- Active without another rollback or hard-freezes with another rollback.
def probe_second_verdict_spec : Prop := ∀ (cooldown : U32) (verdict : RampVerdict),
  (do
    let (next, rollback) ← soft_probe_eval_transition .Freeze 0#u32 cooldown
    match next with
    | .Soft _ wait attempts =>
      let result ← soft_probe_eval_transition verdict attempts wait
      RustM.ok (some (rollback, result))
    | _ => RustM.ok none) =
  .ok (some (true, match verdict with
    | .Improved => (.Active, false)
    | _ => (.Hard, true)))

end Engine.Spec
