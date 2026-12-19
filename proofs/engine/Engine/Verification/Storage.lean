import Engine.Spec.Storage
import Engine.Verification.Scalar

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine

namespace Engine

open Verification.Scalar

theorem recording_seal_spec (phase : recording.Phase) (busy media : Bool) :
    recording.decide_seal phase busy media = .ok recording.Decision.Publish ↔
      (phase = .Running ∨ phase = .Save) ∧ busy = false ∧ media = true := by
  cases phase <;> cases busy <;> cases media <;> simp [recording.decide_seal]

private theorem sub_val (x y : U64) : (UScalar.saturating_sub x y).val = x.val - y.val := by
  change (BitVec.ofNat 64 (max 0 (x.val - y.val))).toNat = _
  rw [BitVec.toNat_ofNat, Nat.max_eq_right (Nat.zero_le _), Nat.mod_eq_of_lt]
  exact lt_of_le_of_lt (Nat.sub_le _ _) x.hmax

private theorem max_val {t} (x y : UScalar t) :
    (if x.val ≤ y.val then y else x).val = max x.val y.val := by
  split <;> omega

theorem ownership_spec (s : I32) :
    download_manager.task_owns_final_file s = .ok (decide (s.val = 3)) := by
  simp [download_manager.task_owns_final_file]
  scalar_tac

theorem retention_spec (x : I32) : ∃ n, download_manager.normalize_retention_days x = .ok n ∧
    n.val = max (-1) (min x.val 3650) := by
  have h : core.mkIOrd.cmp 0#i32 3650#i32 = .ok .Less := by rfl
  simp [download_manager.normalize_retention_days, core.I32.Insts.CoreCmpOrd, core.cmp.Ord.clamp, h]
  split_ifs <;> simp_all <;> scalar_tac

theorem disk_spec (total verified : U64) (allocated : core.option.Option U64) :
    ∃ n, ed2k.remaining_disk_bytes total verified allocated = .ok n ∧
      n.val = total.val - max verified.val (match allocated with
        | .None => 0
        | .Some a => a.val) := by
  cases allocated <;> simp [ed2k.remaining_disk_bytes, core.option.Option.unwrap_or,
    core.U64.Insts.CoreCmpOrd, core.num.U64.saturating_sub,
    rust_primitives.arithmetic.saturating_sub_u64, sub_val, max_val]
  split <;> simp_all

theorem span_spec (i total size : U64) :
    ∃ l r, ed2k.hash.part_span i total size = .ok (l, r) ∧
      l.val = min (i.val * size.val) total.val ∧
      r.val = min ((i.val + 1) * size.val) total.val := by
  have bound : total.val < 2^64 := total.hmax
  simp [ed2k.hash.part_span, core.num.U64.saturating_mul, core.num.U64.saturating_add,
    rust_primitives.arithmetic.saturating_mul_u64, rust_primitives.arithmetic.saturating_add_u64,
    core.U64.Insts.CoreCmpOrd, add_val, mul_val, Nat.add_mul]
  split_ifs <;> simp [add_val, mul_val] <;> omega

theorem adjacent_spec (i j total size : U64) (next : j.val = i.val + 1) :
    ∃ l mid r, ed2k.hash.part_span i total size = .ok (l, mid) ∧
      ed2k.hash.part_span j total size = .ok (mid, r) ∧
      l.val ≤ mid.val ∧ mid.val ≤ r.val ∧ r.val ≤ total.val := by
  obtain ⟨l, mid, a, hl, hm⟩ := span_spec i total size
  obtain ⟨mid', r, b, hm', hr⟩ := span_spec j total size
  have eq : mid' = mid := UScalar.eq_of_val_eq (by rw [hm', next, hm])
  subst mid'
  refine ⟨l, mid, r, a, b, ?_⟩
  simp only [hl, hm, hr, next, Nat.add_mul, Nat.one_mul]
  omega

theorem single_block_spec (total size : U64) :
    ed2k.hash.is_single_block total size = .ok (decide (total.val < size.val)) := by
  simp [ed2k.hash.is_single_block]

end Engine
