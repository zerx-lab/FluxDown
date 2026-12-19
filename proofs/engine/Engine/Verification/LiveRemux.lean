import Engine.Spec.LiveRemux
import Engine.Verification.LiveArithmetic

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine.ts_remux.timing

namespace Engine

open LiveArithmetic

theorem presentation_span_spec : Spec.presentation_span_spec := by
  intro first last tail
  by_cases reversed : last.val < first.val
  · simp [presentation_span, reversed, not_le.mpr reversed]
  have ordered := le_of_not_gt reversed
  obtain ⟨delta, sub, vd⟩ := sub64 last first ordered
  have vt : (UScalar.cast .U64 tail).val = tail.val := by
    have bound : tail.val < 2^32 := tail.hmax
    rw [UScalar.cast_val_eq]
    exact Nat.mod_eq_of_lt (by change tail.val < 2^64; omega)
  have sum := checkedAdd delta (UScalar.cast .U64 tail)
  rw [vd, vt] at sum
  simpa [presentation_span, reversed, ordered, sub, core.U64.Insts.CoreConvertFromU32.from, lift]
    using sum

end Engine
