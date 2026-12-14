import Engine.Spec.RampComposition
import Engine.Verification.Ramp

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine segment_coordinator

namespace Engine

theorem repeated_shrink_spec (s : FreezeState) (first second : U32) :
    (do
      let next ← sustained_shrink_next_state s first
      sustained_shrink_next_state next second) = RustM.ok .Hard := by
  rw [shrink_spec]
  cases s <;> simp [shrink_spec]
  split_ifs <;> simp

private theorem ready_with_slots (ticks wait attempts used : U32) (alive allowed cap : Usize)
    (hasWorkers : allowed.val ≤ alive.val) (hasSlot : allowed.val < cap.val) :
    soft_probe_ready (.Soft ticks wait attempts) false true false false 0#u32 alive allowed cap used =
      .ok (decide (wait.val ≤ ticks.val ∧ attempts.val < 2 ∧ used.val < 6)) := by
  obtain ⟨ready, hReady, hIff⟩ :=
    eligibility_spec (.Soft ticks wait attempts) false true false false 0#u32 alive allowed cap used
  simp [hasWorkers, hasSlot] at hIff
  rw [hReady]
  cases ready <;> simp_all

theorem freeze_probe_cooldown_spec : Spec.freeze_probe_cooldown_spec := by
  intro used elapsed alive allowed cap hasWorkers hasSlot
  rw [freeze_spec]
  by_cases hBudget : used.val < 6
  · simp [hBudget, ready_with_slots _ _ _ _ _ _ _ hasWorkers hasSlot]
  · simp [hBudget, soft_probe_ready]

theorem probe_recheck_spec : Spec.probe_recheck_spec := by
  intro verdict attempts cooldown elapsed used alive allowed cap hasWorkers hasSlot
  cases verdict with
  | Improved => simp [probe_spec .Improved attempts cooldown, soft_probe_ready]
  | Collapse => simp [probe_spec .Collapse attempts cooldown, soft_probe_ready]
  | Freeze =>
    have h := probe_spec .Freeze attempts cooldown
    by_cases hFirst : attempts.val = 0
    · simp only [hFirst, ite_true] at h
      obtain ⟨wait, hEval, hWait⟩ := h
      simp [hEval, ready_with_slots _ _ _ _ _ _ _ hasWorkers hasSlot, hWait, hFirst]
    · simp only [hFirst, ite_false] at h
      rw [h]
      simp [hFirst, soft_probe_ready]

theorem probe_second_verdict_spec : Spec.probe_second_verdict_spec := by
  intro cooldown verdict
  have h := probe_spec .Freeze 0#u32 cooldown
  simp at h
  obtain ⟨wait, hEval, _⟩ := h
  rw [hEval]
  have hSecond := probe_spec verdict 1#u32 wait
  cases verdict <;> simp at hSecond <;> simp [hSecond]

end Engine
