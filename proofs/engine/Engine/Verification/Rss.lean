import Engine.Spec.Rss

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine rss.schedule

namespace Engine

theorem rss_admission_spec : Spec.rss_admission_spec := by
  intro source site remaining
  by_cases positive : 0 < remaining.val
  · cases source <;> cases site <;> simp [site_admission, positive, Nat.ne_of_gt positive]
  · have zero : remaining.val = 0 := by omega
    cases source <;> cases site <;> simp [site_admission, zero]

theorem rss_gap_spec : Spec.rss_gap_spec := rfl

theorem rss_after_completion_spec : Spec.rss_after_completion_spec := by
  intro finished now gap remaining hGap hRemaining
  have gapEq : gap = 1#u64 := by simpa using hGap.symm.trans rss_gap_spec
  subst gap
  rw [((rss_admission_spec false false remaining).1)]
  simp at hRemaining ⊢
  omega

private theorem widen (x : I64) : (IScalar.cast .I128 x).val = x.val := by simp

private theorem widened_sum (x y : I64) : ∃ z : I128,
    (IScalar.cast .I128 x + IScalar.cast .I128 y) = RustM.ok z ∧ z.val = x.val + y.val := by
  have bounds : IScalar.inBounds .I128 (x.val + y.val) := by
    have xl := x.hmin
    have xh := x.hmax
    have yl := y.hmin
    have yh := y.hmax
    norm_num [IScalar.inBounds, IScalarTy.numBits] at *
    omega
  have spec := IScalar.tryMkOpt_eq .I128 (x.val + y.val)
  change ∃ z : I128, IScalar.tryMk .I128
    ((IScalar.cast .I128 x).val + (IScalar.cast .I128 y).val) = RustM.ok z ∧
    z.val = x.val + y.val
  rw [widen, widen]
  cases h : IScalar.tryMkOpt .I128 (x.val + y.val) with
  | none =>
    rw [h] at spec
    exact (spec bounds).elim
  | some key =>
    simp only [h] at spec
    exact ⟨key, by simp [IScalar.tryMk, h, RustM.ofOption], spec.1⟩

theorem rss_deadline_spec : Spec.rss_deadline_spec := by
  intro now last interval enabled fetching
  obtain ⟨key, added, value⟩ := widened_sum last interval
  cases enabled <;> cases fetching <;> simp [due_deadline, lift, added]
  · by_cases le : last.val + interval.val ≤ now.val
    · simp [value, le]
      intro other
      constructor
      · rintro rfl
        exact value
      · intro h
        exact IScalar.eq_of_val_eq (value.trans h.symm)
    · simp [value, le]

end Engine
