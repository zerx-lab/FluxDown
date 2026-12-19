import Engine.Spec.LiveStore

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine.recording.store

namespace Engine

private theorem storeSize (x y : Usize) :
    if x.val + y.val < 2^System.Platform.numBits then
      ∃ n, core.num.Usize.checked_add x y = .ok (.Some n) ∧ n.val = x.val + y.val
    else core.num.Usize.checked_add x y = .ok .None := by
  simp [core.num.Usize.checked_add, core.num.Usize.overflowing_add,
    rust_primitives.arithmetic.overflowing_add_usize, UScalar.overflowing_add, BitVec.uaddOverflow]
  split_ifs with h <;> try omega
  · simp
    change (x.bv + y.bv).toNat = _
    rw [BitVec.toNat_add]
    exact Nat.mod_eq_of_lt h

private theorem storeSigned (z : Int) (h : -2^63 ≤ z ∧ z < 2^63) :
    ∃ n, IScalar.tryMk .I64 z = .ok n ∧ n.val = z := by
  have spec := IScalar.tryMkOpt_eq .I64 z
  cases e : IScalar.tryMkOpt .I64 z with
  | none => rw [e] at spec; exact (spec h).elim
  | some n => simp only [e] at spec; exact ⟨n, by simp [IScalar.tryMk, e, RustM.ofOption], spec.1⟩

open core.option.Option.Insts

@[local simp] private theorem storeSome {α} (x : α) :
    CoreOpsTry_traitTry.branch (.Some x) = .ok (.Continue x) := rfl

@[local simp] private theorem storeNone (α : Type) :
    CoreOpsTry_traitTry.branch (T := α) .None = .ok (.Break .None) := rfl

@[local simp] private theorem storeResidual (α : Type) :
    CoreOpsTry_traitFromResidualOptionNever.from_residual α .None = .ok .None := rfl

theorem live_store_spec : Spec.live_store_spec := by
  intro old pending cursor batch
  cases pending with
  | true => simp [advance]
  | false =>
    by_cases stale : cursor.val ≤ old.next.val
    · simp [advance, stale, not_lt.mpr stale]
    cases batch with
    | none => simp [advance, stale, lt_of_not_ge stale]
    | some pair =>
      obtain ⟨init, media⟩ := pair
      have size := storeSize init media
      split at size
      case isFalse h => simp [advance, stale, lt_of_not_ge stale, size, h]
      case isTrue h =>
        obtain ⟨n, add, vn⟩ := size
        have lim : (IScalar.hcast .Usize core.num.I64.MAX).val =
            min (2^63-1) (2^System.Platform.numBits-1) := by
          rw [IScalar.hcast_val_eq]
          rcases System.Platform.numBits_eq with e|e <;> simp [e] <;> rfl
        have un : old.units.val < 2^64 := old.units.hmax
        have zero : media = 0#usize ↔ media.val = 0 :=
          ⟨fun eq => by simp [eq], fun eq => UScalar.eq_of_val_eq (by simp [eq])⟩
        have full : old.units = core.num.U64.MAX ↔ old.units.val = 2^64 - 1 :=
          ⟨fun eq => by rw [eq]; rfl, fun eq => UScalar.eq_of_val_eq (by rw [eq]; rfl)⟩
        simp [advance, stale, lt_of_not_ge stale, add, lift, lim, h, vn, zero, full]
        by_cases bad : media.val = 0 ∨ 2^63 ≤ n.val ∨ old.units.val = 2^64 - 1
        · split_ifs <;> omega
        have nz : media.val ≠ 0 := by omega
        have small : ¬(9223372036854775807 < init.val + media.val ∨
            2^System.Platform.numBits - 1 < init.val + media.val) := by omega
        have roomForUnit : old.units.val ≠ 18446744073709551615 := by omega
        simp [nz, small, roomForUnit]
        have fits : (n.val : Int) ≤ IScalar.max .I64 := by
          rw [IScalar.max_def]; change (n.val : Int) ≤ 2^63 - 1; omega
        have cast := UScalar.hcast_inBounds_spec .I64 n fits
        simp only [lift, WP.spec_ok] at cast
        have vm : core.num.I64.MAX.val = 2^63 - 1 := by rfl
        obtain ⟨room, sub, vr⟩ := storeSigned
          (core.num.I64.MAX.val - (UScalar.hcast .I64 n).val) (by omega)
        change core.num.I64.MAX - UScalar.hcast .I64 n = RustM.ok room at sub
        simp [sub]
        by_cases over : room.val < old.bytes.val
        · split_ifs <;> omega
        simp [over]
        have ub : old.units.val + 1 < 18446744073709551616 := by omega
        have units : ∃ u, old.units + 1#u64 = RustM.ok u ∧ u.val = old.units.val + 1 := by
          change ∃ u, UScalar.add _ _ = RustM.ok u ∧ _
          simp [UScalar.add, UScalar.tryMk, UScalar.tryMkOpt, ub]
        have lower : -2^63 ≤ old.bytes.val := old.bytes.hmin
        obtain ⟨bytes, sum, vb⟩ := storeSigned (old.bytes.val + (UScalar.hcast .I64 n).val) (by omega)
        change old.bytes + UScalar.hcast .I64 n = RustM.ok bytes at sum
        obtain ⟨u, inc, vu⟩ := units
        rw [ite_eq_left (by omega)]
        exact ⟨u, bytes, by simp [inc, sum], vu, by omega⟩

end Engine
