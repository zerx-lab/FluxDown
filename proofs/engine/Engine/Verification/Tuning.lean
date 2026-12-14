import Engine.Spec.Tuning

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine segment_coordinator

namespace Engine

private theorem positive_cast (x : I32) (h : 0 < x.val) :
    (IScalar.hcast .Usize x).val = x.val.toNat := by
  have hm : x.bv.msb = false := by simp [BitVec.msb_eq_toInt]; omega
  change (x.bv.signExtend System.Platform.numBits).toNat = x.bv.toInt.toNat
  rw [BitVec.signExtend_eq_setWidth_of_msb_false hm, BitVec.toNat_setWidth,
    BitVec.toInt_eq_toNat_of_msb hm, Int.toNat_natCast, Nat.mod_eq_of_lt]
  have hb : x.bv.toNat < 2^32 := x.bv.isLt
  rcases System.Platform.numBits_eq with e|e <;> rw [e] <;> omega

private theorem min_val {t} (x y : UScalar t) :
    (if x.val ≤ y.val then x else y).val = min x.val y.val := by
  split <;> omega

theorem hint_spec (proven useful : Usize) :
    ∃ n, beneficial_hint_scale proven useful = .ok n ∧ n.val = min proven.val useful.val := by
  simp [beneficial_hint_scale, core.Usize.Insts.CoreCmpOrd, min_val]

theorem cap_spec (requested : Usize) (cap : I32) :
    ∃ n, intercept.cap_connections requested cap = .ok n ∧
      n.val = if cap.val ≤ 0 then requested.val else min (max 1 requested.val) cap.val.toNat := by
  simp [intercept.cap_connections, core.Usize.Insts.CoreCmpOrd, lift]
  by_cases h : 0 < cap.val
  · have hc := positive_cast cap h
    simp [h]
    split_ifs <;> scalar_tac
  · simp [h, le_of_not_gt h]

theorem ed2k_spec (count : I32) (left : Usize) :
    ∃ n, ed2k.ed2k_concurrency count left = .ok n ∧
      n.val = min (max 1 left.val) (if count.val ≤ 0 then 4 else min 8 count.val.toNat) := by
  have h : core.mkUOrd.cmp 1#usize 8#usize = .ok .Less := by rfl
  simp [ed2k.ed2k_concurrency, ed2k.DEFAULT_ED2K_CONCURRENCY,
    ed2k.MAX_ED2K_CONCURRENCY, core.Usize.Insts.CoreCmpOrd, core.cmp.Ord.clamp, h]
  by_cases hp : 0 < count.val
  · have hc := positive_cast count hp
    simp [not_le.mpr hp, hc]
    split_ifs <;> scalar_tac
  · simp [le_of_not_gt hp]
    split_ifs <;> scalar_tac

theorem hls_spec (count : I32) (left : Usize) :
    ∃ n, hls_downloader.hls_concurrency count left = .ok n ∧
      n.val = min (max 1 left.val) (if count.val ≤ 0 then 8 else min 16 count.val.toNat) := by
  have h : core.mkUOrd.cmp 1#usize 16#usize = .ok .Less := by rfl
  simp [hls_downloader.hls_concurrency, hls_downloader.DEFAULT_HLS_CONCURRENCY,
    hls_downloader.MAX_HLS_CONCURRENCY, core.Usize.Insts.CoreCmpOrd, core.cmp.Ord.clamp, h]
  by_cases hp : 0 < count.val
  · have hc := positive_cast count hp
    simp [not_le.mpr hp, hc]
    split_ifs <;> scalar_tac
  · simp [le_of_not_gt hp]
    split_ifs <;> scalar_tac

private theorem buffer_mul (x y z : Usize) (h : x.val * y.val = z.val) :
    x * y = RustM.ok z := by
  change UScalar.mul _ _ = _
  have bound : z.val < 2 ^ System.Platform.numBits := z.hmax
  simp [UScalar.mul, UScalar.tryMk, UScalar.tryMkOpt, h, bound]
  apply UScalar.eq_of_val_eq
  simp

theorem buffer_spec (left : I64) :
    buf_writer_capacity_for_segment left = .ok
      (if left.val < 4194304 then 262144#usize else
       if left.val < 33554432 then 524288#usize else 1048576#usize) := by
  have small : 256#usize * 1024#usize = RustM.ok 262144#usize := buffer_mul _ _ _ (by simp)
  have medium : 512#usize * 1024#usize = RustM.ok 524288#usize := buffer_mul _ _ _ (by simp)
  have large : 1024#usize * 1024#usize = RustM.ok 1048576#usize := buffer_mul _ _ _ (by simp)
  have t1 : buf_writer_capacity_for_segment.THRESHOLD_MEDIUM = .ok 4194304#i64 := by
    unfold buf_writer_capacity_for_segment.THRESHOLD_MEDIUM
    have m : 4#i64 * 1024#i64 = RustM.ok 4096#i64 := by rfl
    simp [m]
    rfl
  have t2 : buf_writer_capacity_for_segment.THRESHOLD_LARGE = .ok 33554432#i64 := by
    unfold buf_writer_capacity_for_segment.THRESHOLD_LARGE
    have m : 32#i64 * 1024#i64 = RustM.ok 32768#i64 := by rfl
    simp [m]
    rfl
  simp [buf_writer_capacity_for_segment, t1, t2, small, medium, large, BUF_WRITER_CAPACITY_SMALL,
    BUF_WRITER_CAPACITY_MEDIUM, BUF_WRITER_CAPACITY_LARGE]
  split_ifs <;> first | rfl | omega

theorem nodes_spec (bytes : I64) (cap : I32) :
    ∃ n, cdn.auto_max_nodes bytes cap = .ok n ∧
      n.val = min (max 2 cap.val.toNat) (if bytes.val < 33554432 then 2 else
        if bytes.val < 268435456 then 3 else if bytes.val < 1073741824 then 4 else 6) := by
  have h : core.mkUOrd.cmp 2#usize 8#usize = .ok .Less := by rfl
  have m32 : 32#i64 * 1024#i64 = RustM.ok 32768#i64 := by rfl
  have m32768 : 32768#i64 * 1024#i64 = RustM.ok 33554432#i64 := by rfl
  have m256 : 256#i64 * 1024#i64 = RustM.ok 262144#i64 := by rfl
  have m262144 : 262144#i64 * 1024#i64 = RustM.ok 268435456#i64 := by rfl
  have m1024 : 1024#i64 * 1024#i64 = RustM.ok 1048576#i64 := by rfl
  have m1048576 : 1048576#i64 * 1024#i64 = RustM.ok 1073741824#i64 := by rfl
  simp [cdn.auto_max_nodes, m32, m32768, m256, m262144, m1024, m1048576,
    core.I32.Insts.CoreCmpOrd, core.Usize.Insts.CoreCmpOrd,
    core.cmp.Ord.clamp, cdn.MAX_NODES_LIMIT, h, lift]
  have hc : (IScalar.hcast .Usize (if cap.val ≤ 2 then 2#i32 else cap)).val = max 2 cap.val.toNat := by
    split <;> rw [positive_cast] <;> scalar_tac
  split_ifs <;> simp_all <;> split_ifs <;> scalar_tac

theorem retry_spec (pinned fallback openEnded plain transport : Bool) :
    (do
      let fast ← sys_fast_release fallback openEnded plain
      segment_retry_budget pinned fast transport) =
    RustM.ok (if pinned ∨ (fallback ∧ ¬openEnded ∧ ¬plain ∧ transport) then 2#u32 else 5#u32) := by
  cases pinned <;> cases fallback <;> cases openEnded <;> cases plain <;> cases transport <;>
    simp [sys_fast_release, segment_retry_budget, MAX_RETRIES, PINNED_NODE_MAX_RETRIES]

end Engine
