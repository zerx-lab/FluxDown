import Delivery.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_protocol rpc

namespace Delivery.Spec

-- 任何非空交集必须返回共同支持的最大值，空交集（含倒置区间）必须拒绝。
def negotiation_spec : Prop :=
  ∀ (lo hi : U32),
    let common := fun v : U32 => lo.val ≤ v.val ∧ v.val ≤ hi.val ∧
      MIN_PROTOCOL_VERSION.val ≤ v.val ∧ v.val ≤ PROTOCOL_VERSION.val
    (rpc.common_protocol lo hi = .ok .None ∧ ∀ v, ¬ common v) ∨
    ∃ v, rpc.common_protocol lo hi = .ok (.Some v) ∧ common v ∧
      ∀ w, common w → w.val ≤ v.val

end Delivery.Spec
