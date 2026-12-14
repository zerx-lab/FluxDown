import Delivery.Spec.Normalization

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_protocol event

namespace Delivery

private theorem sub_val (x y : U64) : (UScalar.saturating_sub x y).val = x.val - y.val := by
  change (BitVec.ofNat 64 (max 0 (x.val - y.val))).toNat = _
  rw [BitVec.toNat_ofNat, Nat.max_eq_right (Nat.zero_le _), Nat.mod_eq_of_lt]
  exact lt_of_le_of_lt (Nat.sub_le _ _) x.hmax

theorem normalization_spec (sequence : U64) (previous : core.option.Option U64) :
    ∃ left, coverage_start sequence previous = .ok left ∧
      left.val = coverageStartValue sequence previous := by
  cases previous with
  | none =>
    refine ⟨UScalar.saturating_sub sequence 1#u64, ?_, ?_⟩
    · simp [coverage_start, core.num.U64.saturating_sub,
        rust_primitives.arithmetic.saturating_sub_u64]
    · simpa [coverageStartValue] using sub_val sequence 1#u64
  | some left => exact ⟨left, rfl, rfl⟩

end Delivery
