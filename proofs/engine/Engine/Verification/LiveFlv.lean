import Engine.Spec.LiveFlv
import Engine.Verification.Scalar

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine.flv_downloader.parser

namespace Engine

private theorem add_pointer (x : Usize) (h : x.val ≤ 65536) :
    ∃ n, x + 4#usize = RustM.ok n ∧ n.val = x.val + 4 := by
  have bound : x.val + 4 < 2 ^ System.Platform.numBits := by
    rcases System.Platform.numBits_eq with e|e <;> rw [e] <;> omega
  change ∃ n, UScalar.add _ _ = RustM.ok n ∧ _
  simp [UScalar.add, UScalar.tryMk, UScalar.tryMkOpt, bound]

theorem flv_header_spec : Spec.flv_header_spec := by
  intro offset
  by_cases h : 9 ≤ offset.val ∧ offset.val ≤ 65536
  · obtain ⟨n, hn, value⟩ := add_pointer offset h.2
    simp [header_bytes, MAX_HEADER, BACK_POINTER, h, not_lt.mpr h.1, not_lt.mpr h.2, hn, value]
  · simp [header_bytes, MAX_HEADER, BACK_POINTER, h]
    omega

theorem flv_tag_spec : Spec.flv_tag_spec := by
  intro payload
  have overhead : TAG_OVERHEAD = .ok 15#usize := by
    obtain ⟨n, hn, value⟩ := add_pointer 11#usize (by simp)
    have eq : n = 15#usize := UScalar.eq_of_val_eq (by simp [value])
    simp [TAG_OVERHEAD, TAG_HEADER, BACK_POINTER, hn, eq]
  have big : 16777216 < 2 ^ UScalarTy.Usize.numBits - 1 := by
    change 16777216 < 2 ^ System.Platform.numBits - 1
    rcases System.Platform.numBits_eq with e|e <;> rw [e] <;> omega
  simp [tag_bytes, MAX_TAG, overhead, core.num.Usize.saturating_add,
    rust_primitives.arithmetic.saturating_add_usize, Verification.Scalar.add_val]
  split_ifs <;> simp_all <;> try omega
  rw [Verification.Scalar.add_val]
  simp
  omega

theorem flv_aac_spec : Spec.flv_aac_spec := by
  intro configured packet bytes
  cases configured <;> simp [aac_sample] <;> split_ifs <;> first | rfl | scalar_tac

theorem flv_avc_spec : Spec.flv_avc_spec := by
  intro kind bytes
  simp [avc_sample, Nat.succ_le_iff]
  split_ifs <;> simp_all

end Engine
