import Delivery.Spec.Negotiation

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_protocol rpc

namespace Delivery

theorem negotiation_spec (lo hi : U32) :
    let common := fun v : U32 => lo.val ≤ v.val ∧ v.val ≤ hi.val ∧
      MIN_PROTOCOL_VERSION.val ≤ v.val ∧ v.val ≤ PROTOCOL_VERSION.val
    (rpc.common_protocol lo hi = .ok .None ∧ ∀ v, ¬ common v) ∨
    ∃ v, rpc.common_protocol lo hi = .ok (.Some v) ∧ common v ∧
      ∀ w, common w → w.val ≤ v.val := by
  simp [rpc.common_protocol, core.U32.Insts.CoreCmpOrd]
  split_ifs <;> simp <;> grind

end Delivery
