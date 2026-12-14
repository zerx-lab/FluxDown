import Delivery.Spec.RuntimeSamples

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_protocol event

namespace Delivery

theorem runtime_retained_spec (status : I32) :
    runtime_retained status = .ok (if status = 3#i32 then false else true) := by
  by_cases h : status = 3#i32 <;> simp [runtime_retained, h]

theorem sample_spec (old next : U64) (status : I32) :
    sample_is_stale old next = .ok (decide (old.val ≠ 0 ∧ next.val ≤ old.val)) ∧
    runtime_retained status = .ok (decide (status.val ≠ 3)) ∧
    ((sample_is_stale old next = .ok false ∧ runtime_retained status = .ok true) ↔
      (old.val = 0 ∨ old.val < next.val) ∧ status.val ≠ 3) := by
  have stale : sample_is_stale old next = .ok (decide (old.val ≠ 0 ∧ next.val ≤ old.val)) := by
    by_cases h : old.val = 0 <;> simp [sample_is_stale, h]
  have retained : runtime_retained status = .ok (decide (status.val ≠ 3)) := by
    have completed : status = 3#i32 ↔ status.val = 3 := by scalar_tac
    by_cases h : status.val = 3 <;> simp [runtime_retained_spec, completed, h]
  refine ⟨stale, retained, ?_⟩
  simp [sample_is_stale, runtime_retained]
  omega

end Delivery
