import Engine.Spec.LiveDash
import Engine.Verification.LiveArithmetic

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine.dash_downloader.live.timeline

namespace Engine

open LiveArithmetic

private theorem signedMk (z : Int) (h : -2^127 ≤ z ∧ z < 2^127) :
    ∃ n, IScalar.tryMk .I128 z = .ok n ∧ n.val = z := by
  have spec := IScalar.tryMkOpt_eq .I128 z
  cases e : IScalar.tryMkOpt .I128 z with
  | none => rw [e] at spec; exact (spec h).elim
  | some n => simp only [e] at spec; exact ⟨n, by simp [IScalar.tryMk, e, RustM.ofOption], spec.1⟩

private theorem unsignedMk {ty} (z : Nat) (h : z < 2^ty.numBits) :
    ∃ n, UScalar.tryMk ty z = .ok n ∧ n.val = z := by
  have spec := UScalar.tryMkOpt_eq ty z
  cases e : UScalar.tryMkOpt ty z with
  | none => rw [e] at spec; exact (spec h).elim
  | some n => simp only [e] at spec; exact ⟨n, by simp [UScalar.tryMk, e, RustM.ofOption], spec.1⟩

private theorem widenDash (x : U64) : (UScalar.hcast .I128 x).val = x.val := by
  have bound : x.val < 2^64 := x.hmax
  have h := UScalar.hcast_inBounds_spec .I128 x (by rw [IScalar.max_def]; change (x.val : Int) ≤ 2^127 - 1; omega)
  simpa only [lift, WP.spec_ok] using h

theorem dash_timeline_spec : Spec.dash_timeline_spec := by
  intro scale entries
  have limit : (UScalar.cast .Usize LIMIT).val = 10000 := by
    simp [LIMIT, UScalar.cast_val_eq]; cases System.Platform.numBits_eq <;> simp [*]
  simp [valid_timeline, lift, limit, Nat.pos_iff_ne_zero]
  split_ifs <;> simp_all

theorem dash_interval_spec : Spec.dash_interval_spec := by
  intro start previous duration partialUnit
  cases partialUnit <;> simp [valid_interval]
  split_ifs <;> simp_all
  omega

theorem dash_availability_spec : Spec.dash_availability_spec := by
  intro atTime now depth h
  by_cases early : now.val < atTime.val
  · simp [availability, early]
  cases depth with
  | none => simp [availability, early]
  | some d =>
    have lo : -2^127 ≤ atTime.val := atTime.hmin
    have hd := h d rfl
    obtain ⟨e, add, ve⟩ := signedMk (atTime.val + d.val) (by omega)
    change atTime + d = RustM.ok e at add
    simp [availability, early, add, ve]
    split_ifs <;> first | rfl | omega

private theorem truncBounds (n d : Int) (hn : 0 ≤ n) (hd : 0 < d) :
    n.tdiv d * d ≤ n ∧ n < n.tdiv d * d + d := by
  rw [Int.tdiv_eq_ediv, ite_eq_left (Or.inl hn), add_zero, mul_comm]
  have h := Int.emod_add_mul_ediv n d
  have lo := Int.emod_nonneg n hd.ne'
  have hi := Int.emod_lt_of_pos n hd
  omega

private theorem signedDiv (x y : I128) (h : 0 < y.val) :
    ∃ n, x / y = RustM.ok n ∧ n.val = x.val.tdiv y.val :=
  IScalar.div_spec h.ne' (by omega)

theorem dash_presentation_spec : Spec.dash_presentation_spec := by
  intro tick offset scale hs
  have ht : tick.val < 2^64 := tick.hmax
  have ho : offset.val < 2^64 := offset.hmax
  have hi : scale.val < 2^64 := scale.hmax
  let divisor := UScalar.hcast .I128 scale
  have vd : divisor.val = scale.val := widenDash scale
  have hd : 0 < divisor.val := by omega
  obtain ⟨diff, sub, vdiff⟩ := signedMk ((tick.val : Int) - offset.val) (by omega)
  rw [← widenDash tick, ← widenDash offset] at sub
  change UScalar.hcast .I128 tick - UScalar.hcast .I128 offset = RustM.ok diff at sub
  have vns : NS.val = 1000000000 := by simp [NS]
  obtain ⟨ns, mul, vn⟩ := signedMk (diff.val * NS.val) (by rw [vns]; omega)
  change diff * NS = RustM.ok ns at mul
  rw [vdiff, vns] at vn
  simp [presentation, core.I128.Insts.CoreConvertFromU64.from, sub, mul]
  by_cases pos : 0 < ns.val
  · obtain ⟨sum, add, vs⟩ := signedMk (ns.val + divisor.val) (by omega)
    change ns + divisor = RustM.ok sum at add
    obtain ⟨num, dec, vu⟩ := signedMk (sum.val - (1#i128).val) (by simp; omega)
    change sum - 1#i128 = RustM.ok num at dec
    simp at vu
    obtain ⟨q, div, vq⟩ := signedDiv num divisor hd
    have h := truncBounds num.val divisor.val (by omega) hd
    refine ⟨q, ?_, ?_⟩
    · unfold divisor at add div
      simp [pos, add, dec, div]
    rw [← vn, ← vd, vq, sub_mul, one_mul]
    omega
  · obtain ⟨q, div, vq⟩ := signedDiv ns divisor hd
    have h := truncBounds (-ns.val) divisor.val (by omega) hd
    rw [Int.neg_tdiv, neg_mul] at h
    refine ⟨q, by simp [pos]; exact div, ?_⟩
    rw [← vn, ← vd, vq, sub_mul, one_mul]
    omega

private theorem checkedMul (x y : U64) :
    if x.val * y.val < 2^64 then
      ∃ n, core.num.U64.checked_mul x y = .ok (.Some n) ∧ n.val = x.val * y.val
    else core.num.U64.checked_mul x y = .ok .None := by
  simp [core.num.U64.checked_mul, core.num.U64.overflowing_mul,
    rust_primitives.arithmetic.overflowing_mul_u64, uoverflowing_mul]
  split_ifs with h <;> try omega
  · simp
    change (x.bv * y.bv).toNat = _
    rw [BitVec.toNat_mul]
    exact Nat.mod_eq_of_lt h

private theorem checkedWideMul (x y : U128) :
    if x.val * y.val < 2^128 then
      ∃ n, core.num.U128.checked_mul x y = .ok (.Some n) ∧ n.val = x.val * y.val
    else core.num.U128.checked_mul x y = .ok .None := by
  simp [core.num.U128.checked_mul, core.num.U128.overflowing_mul,
    rust_primitives.arithmetic.overflowing_mul_u128, uoverflowing_mul]
  split_ifs with h <;> try omega
  · simp
    change (x.bv * y.bv).toNat = _
    rw [BitVec.toNat_mul]
    exact Nat.mod_eq_of_lt h

private theorem unsignedRem {ty} (x y : UScalar ty) (h : y.val ≠ 0) :
    ∃ n, x % y = RustM.ok n ∧ n.val = x.val % y.val := by
  change ∃ n, UScalar.rem x y = RustM.ok n ∧ _
  simp [UScalar.rem, h]
  exact BitVec.toNat_umod

private theorem unsignedCeil {ty} (x y one : UScalar ty) (h : 0 < y.val) (ho : one.val = 1) :
    ∃ n, (do
      let q ← x / y
      let r ← x % y
      if 0 < r.val then q + one else RustM.ok q) = RustM.ok n ∧
      n.val = Spec.dashCeiling x.val y.val := by
  obtain ⟨q, div, vq⟩ := UScalar.div_spec x h.ne'
  obtain ⟨r, rem, vr⟩ := unsignedRem x y h.ne'
  by_cases zero : x.val % y.val = 0
  · exact ⟨q, by simp [div, rem, vr, zero], by simp [Spec.dashCeiling, zero, vq]⟩
  have hx : 0 < x.val := by by_contra! hz; simp [Nat.eq_zero_of_le_zero hz] at zero
  have hy : 1 < y.val := by
    by_contra! hz
    apply zero
    rw [show y.val = 1 by omega, Nat.mod_one]
  have lt := Nat.div_lt_self hx hy
  have max := x.hmax
  obtain ⟨n, add, vn⟩ := unsignedMk (ty := ty) (q.val + one.val) (by omega)
  change q + one = RustM.ok n at add
  exact ⟨n, by simp [div, rem, vr, Nat.pos_of_ne_zero zero, add],
    by simp [vn, ho, vq, Spec.dashCeiling, zero]⟩

private theorem ceil64 (x y : U64) (h : 0 < y.val) :
    ∃ n, core.num.U64.div_ceil x y = .ok n ∧ n.val = Spec.dashCeiling x.val y.val := by
  simpa [core.num.U64.div_ceil] using unsignedCeil x y 1#u64 h rfl

private theorem ceil128 (x y : U128) (h : 0 < y.val) :
    ∃ n, core.num.U128.div_ceil x y = .ok n ∧ n.val = Spec.dashCeiling x.val y.val := by
  simpa [core.num.U128.div_ceil] using unsignedCeil x y 1#u128 h rfl

theorem dash_number_spec : Spec.dash_number_spec := by
  intro first count successor hc
  cases successor
  · obtain ⟨last, sub, vl⟩ := sub64 count 1#u64 (by simp; omega)
    have h := checkedAdd first last
    have eq : first.val + last.val = first.val + count.val - 1 := by simp at vl; omega
    simpa [run_number, sub, eq] using h
  · simpa [run_number] using checkedAdd first count

-- hax uses Rust's Try::branch and FromResidual for checked arithmetic followed by `?`.
open core.option.Option.Insts

@[local simp] private theorem dashSome {α} (x : α) :
    CoreOpsTry_traitTry.branch (.Some x) = .ok (.Continue x) := rfl

@[local simp] private theorem dashNone (α : Type) :
    CoreOpsTry_traitTry.branch (T := α) .None = .ok (.Break .None) := rfl

@[local simp] private theorem dashResidual (α : Type) :
    CoreOpsTry_traitFromResidualOptionNever.from_residual α .None = .ok .None := rfl

theorem dash_bounds_spec : Spec.dash_bounds_spec := by
  intro total start duration count
  have h := checkedAdd total count
  split at h
  · obtain ⟨size, add, vs⟩ := h
    by_cases limit : 10000 < size.val
    · have bad : ¬ total.val + count.val ≤ 10000 := by omega
      simp [run_bounds, add, LIMIT, limit, bad]
    have ok : total.val + count.val ≤ 10000 := by omega
    have hm := checkedMul count duration
    split at hm
    · obtain ⟨span, mul, vm⟩ := hm
      have he := checkedAdd start span
      split at he
      · obtain ⟨stop, finish, ve⟩ := he
        have small : start.val + count.val * duration.val < 2^64 := by omega
        simp only [ok, small, and_self, ↓reduceIte]
        exact ⟨size, stop, by simp [run_bounds, add, LIMIT, limit, mul, finish], vs, by rw [ve, vm]⟩
      · have large : ¬ start.val + count.val * duration.val < 2^64 := by omega
        simp [run_bounds, add, LIMIT, ok, mul, he]
        omega
    · have large : ¬ start.val + count.val * duration.val < 2^64 := by omega
      simp [run_bounds, add, LIMIT, ok, hm]
      omega
  · have bad : ¬ total.val + count.val ≤ 10000 := by omega
    simp [run_bounds, h, bad]

theorem dash_period_spec : Spec.dash_period_spec := by
  intro ns scale offset
  have hm := checkedWideMul ns (UScalar.cast .U128 scale)
  rw [U64.cast_U128_val_eq] at hm
  split at hm
  · rename_i small
    simp only [small, true_and]
    obtain ⟨product, mul, vp⟩ := hm
    have nsval : (IScalar.hcast .U128 NS).val = 1000000000 := by simp [NS]
    obtain ⟨ticks, ceil, vt⟩ := ceil128 product (IScalar.hcast .U128 NS) (by omega)
    rw [vp, nsval] at vt
    have ha := checkedAdd offset (UScalar.cast .U64 ticks)
    have vmax : U64.rMax = 18446744073709551615 := by decide +kernel
    by_cases huge : 18446744073709551615 < ticks.val
    · have large : ¬ offset.val + Spec.dashCeiling (ns.val * scale.val) 1000000000 < 2^64 := by omega
      rw [ite_eq_right_iff.mpr (fun h => (large h).elim)]
      simp [period_end, core.U128.Insts.CoreConvertFromU64.from, lift, mul, ceil,
        core.num.U64.MAX, vmax, huge]
    · have cast : (UScalar.cast .U64 ticks).val = ticks.val := by
        rw [UScalar.cast_val_eq]
        exact Nat.mod_eq_of_lt (by change ticks.val < 2^64; omega)
      rw [cast, vt] at ha
      simpa [period_end, core.U128.Insts.CoreConvertFromU64.from, lift, mul, ceil,
        core.num.U64.MAX, vmax, huge] using ha
  · rename_i large
    simp only [large, false_and, ↓reduceIte]
    simp [period_end, core.U128.Insts.CoreConvertFromU64.from, hm]

private theorem positiveCeil (n d : Nat) (hn : 0 < n) : 0 < Spec.dashCeiling n d := by
  unfold Spec.dashCeiling
  split
  · rename_i hz
    rw [Nat.add_zero]
    apply Nat.pos_of_ne_zero
    intro hd
    have eq := Nat.div_add_mod n d
    rw [hd, Nat.mul_zero, hz, Nat.zero_add] at eq
    exact hn.ne eq
  · exact Nat.succ_pos _

theorem dash_repeat_spec : Spec.dash_repeat_spec := by
  intro r start duration boundary successor hd
  dsimp only
  by_cases nonneg : 0 ≤ r.val
  · have hi : r.val < 2^63 := r.hmax
    have hv := IScalar.hcast_inBounds_spec .U64 r ⟨nonneg, by rw [UScalar.max_def]; norm_num [UScalarTy.numBits]; omega⟩
    simp only [lift, WP.spec_ok] at hv
    obtain ⟨n, add, vn⟩ := unsignedMk (ty := .U64) ((IScalar.hcast .U64 r).val + (1#u64).val)
      (by change (IScalar.hcast .U64 r).val + 1 < 2^64; omega)
    change IScalar.hcast .U64 r + 1#u64 = RustM.ok n at add
    simp [repeat_count, nonneg, lift, add]
    simp at vn
    omega
  by_cases invalid : r.val ≠ -1
  · simp [repeat_count, nonneg, invalid]
  cases boundary with
  | none => simp [repeat_count, nonneg, invalid]
  | some stop =>
    by_cases empty : stop.val ≤ start.val
    · simp [repeat_count, nonneg, invalid, empty]
    obtain ⟨span, sub, vs⟩ := sub64 stop start (by omega)
    obtain ⟨n, ceil, vn⟩ := ceil64 span duration hd
    have pos := positiveCeil span.val duration.val (by omega)
    obtain ⟨rem, modEq, vr⟩ := unsignedRem span duration hd.ne'
    cases successor
    · simp [repeat_count, nonneg, invalid, empty, sub, ceil, vn, ← vs, pos]
    · by_cases exactFit : span.val % duration.val = 0
      · have rz : rem = 0#u64 := UScalar.eq_of_val_eq (by rw [vr, exactFit]; rfl)
        simp [repeat_count, nonneg, invalid, empty, sub, core.num.U64.is_multiple_of, hd.ne',
          modEq, rz, exactFit, ceil, vn, ← vs, pos]
      · simp [repeat_count, nonneg, invalid, empty, sub, core.num.U64.is_multiple_of, hd.ne',
          modEq, vr, exactFit, ← vs]

end Engine
