import Delivery.Invariants.Frames

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_protocol event

namespace Delivery.Spec

-- 显式端点原样保留，缺省端点在零处饱和。
def normalization_spec : Prop :=
  ∀ (sequence : U64) (previous : core.option.Option U64),
    ∃ left, coverage_start sequence previous = .ok left ∧
      left.val = coverageStartValue sequence previous

-- 缺省端点时，同一代的新帧只有恰好接续游标才会被接受。
def legacy_frame_spec : Prop :=
  ∀ (same : Bool) (cursor sequence : U64),
    (do
      let left ← coverage_start sequence .None
      classify_frame same cursor sequence left) =
    .ok (if same then
      if sequence.val ≤ cursor.val then .Skip
      else if sequence.val = cursor.val + 1 then .Accept else .Resync
    else .Resync)

end Delivery.Spec
