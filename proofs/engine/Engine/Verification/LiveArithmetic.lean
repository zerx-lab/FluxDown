import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc

namespace Engine.LiveArithmetic

theorem checkedAdd (x y : U64) :
    if x.val + y.val < 2^64 then
      ∃ n, core.num.U64.checked_add x y = .ok (.Some n) ∧ n.val = x.val + y.val
    else core.num.U64.checked_add x y = .ok .None := by
  simp [core.num.U64.checked_add, core.num.U64.overflowing_add,
    rust_primitives.arithmetic.overflowing_add_u64, UScalar.overflowing_add, BitVec.uaddOverflow]
  split_ifs with h <;> try omega
  · simp
    change (x.bv + y.bv).toNat = _
    rw [BitVec.toNat_add]
    exact Nat.mod_eq_of_lt h

theorem sub64 (x y : U64) (h : y.val ≤ x.val) :
    ∃ n, x - y = RustM.ok n ∧ n.val = x.val - y.val := by
  change ∃ n, UScalar.sub x y = RustM.ok n ∧ _
  simp [UScalar.sub, not_lt.mpr h]
  change (BitVec.ofNat 64 (x.val - y.val)).toNat = _
  rw [BitVec.toNat_ofNat]
  exact Nat.mod_eq_of_lt (lt_of_le_of_lt (Nat.sub_le _ _) x.hmax)

end Engine.LiveArithmetic
