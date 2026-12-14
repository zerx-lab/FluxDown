import Delivery.Spec.Frames
import Delivery.Verification.Normalization

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_protocol event

namespace Delivery

theorem frame_spec (same : Bool) (cursor seq prev : U64) :
    (classify_frame same cursor seq prev = .ok .Accept ↔
      same = true ∧ prev.val ≤ cursor.val ∧ cursor.val < seq.val) ∧
    (classify_frame same cursor seq prev = .ok .Skip ↔
      same = true ∧ seq.val ≤ cursor.val) ∧
    (classify_frame same cursor seq prev = .ok .Resync ↔
      same = false ∨ (cursor.val < seq.val ∧ cursor.val < prev.val)) := by
  cases same <;> simp [classify_frame]
  split_ifs <;> simp <;> scalar_tac

theorem frame_step_spec : Spec.frame_step_spec := by
  intro same cursor seq prev
  obtain ⟨left, normalized, left_val⟩ := normalization_spec seq prev
  have rules := frame_spec same cursor seq left
  cases same with
  | false =>
    have verdict := rules.2.2.mpr (Or.inl rfl)
    simp [frame_step, normalized, verdict]
  | true =>
    by_cases old : seq.val ≤ cursor.val
    · have verdict := rules.2.1.mpr ⟨rfl, old⟩
      simp [frame_step, normalized, verdict, old]
    · by_cases covers : coverageStartValue seq prev ≤ cursor.val
      · have verdict := rules.1.mpr ⟨rfl, by omega, by omega⟩
        simp [frame_step, normalized, verdict, old, covers]
      · have verdict := rules.2.2.mpr (Or.inr ⟨by omega, by omega⟩)
        simp [frame_step, normalized, verdict, old, covers]

theorem replay_spec (cursor seq prev older left : U64)
    (ha : classify_frame true cursor seq prev = .ok .Accept) (h : older.val ≤ seq.val) :
    cursor.val < seq.val ∧ classify_frame true seq older left = .ok .Skip := by
  exact ⟨((frame_spec _ _ _ _).1.mp ha).2.2, (frame_spec _ _ _ _).2.1.mpr ⟨rfl, h⟩⟩

theorem legacy_frame_spec : Spec.legacy_frame_spec := by
  intro same cursor sequence
  obtain ⟨left, normalized, left_val⟩ := normalization_spec sequence .None
  change left.val = sequence.val - 1 at left_val
  cases same with
  | false =>
    simpa [normalized] using (frame_spec false cursor sequence left).2.2.mpr (Or.inl rfl)
  | true =>
    by_cases old : sequence.val ≤ cursor.val
    · simpa [normalized, old] using (frame_spec true cursor sequence left).2.1.mpr ⟨rfl, old⟩
    · by_cases next : sequence.val = cursor.val + 1
      · simpa [normalized, old, next] using
          (frame_spec true cursor sequence left).1.mpr ⟨rfl, by omega, by omega⟩
      · simpa [normalized, old, next] using
          (frame_spec true cursor sequence left).2.2.mpr (Or.inr ⟨by omega, by omega⟩)

end Delivery
