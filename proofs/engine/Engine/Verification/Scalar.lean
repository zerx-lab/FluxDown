import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc

namespace Engine.Verification.Scalar

-- 用数值投影表达标准库运算，避免把饱和误当作无界算术。
theorem mul_val {t} (x y : UScalar t) :
    (usaturating_mul x y).val = min (2^t.numBits - 1) (x.val * y.val) := by
  change (BitVec.ofNat _ (min (UScalar.max t) (x.val * y.val))).toNat = _
  rw [BitVec.toNat_ofNat, UScalar.max_def, Nat.mod_eq_of_lt]
  have : 0 < 2^t.numBits := by positivity
  omega

theorem add_val {t} (x y : UScalar t) :
    (UScalar.saturating_add x y).val = min (2^t.numBits - 1) (x.val + y.val) := by
  change (BitVec.ofNat _ (min (UScalar.max t) (x.val + y.val))).toNat = _
  rw [BitVec.toNat_ofNat, UScalar.max_def, Nat.mod_eq_of_lt]
  have : 0 < 2^t.numBits := by positivity
  omega

end Engine.Verification.Scalar
