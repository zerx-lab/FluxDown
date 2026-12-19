import Engine.Spec.LiveHls

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine hls_downloader.live_resume

namespace Engine

theorem hls_mode_spec : Spec.hls_mode_spec := by
  intro saved rolling
  cases saved <;> cases rolling <;> simp [recording_mode]

private theorem window_sub_val (x y : U64) :
    (UScalar.saturating_sub x y).val = x.val - y.val := by
  change (BitVec.ofNat 64 (max 0 (x.val - y.val))).toNat = _
  rw [BitVec.toNat_ofNat, Nat.max_eq_right (Nat.zero_le _), Nat.mod_eq_of_lt]
  exact lt_of_le_of_lt (Nat.sub_le _ _) x.hmax

theorem hls_window_spec : Spec.hls_window_spec := by
  intro next first count
  cases next <;> simp [live_window, core.U64.Insts.CoreCmpOrd,
    core.num.U64.saturating_sub, rust_primitives.arithmetic.saturating_sub_u64,
    window_sub_val]
  split_ifs <;> simp_all [window_sub_val]
  all_goals constructor <;> intros <;> omega

theorem hls_request_spec : Spec.hls_request_spec := by
  intro gap dropped
  cases gap <;> cases dropped <;> simp [request_segment]

theorem hls_tail_spec : Spec.hls_tail_spec := by
  intro saved attempted last
  cases saved <;> cases attempted <;> simp [tail_action] <;>
    split_ifs <;> simp_all <;> omega

end Engine
