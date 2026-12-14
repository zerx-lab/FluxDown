import Pairing.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_link

namespace Pairing.Spec

-- 无批准不入册，普通配对入册但不授权。名册重验在 HMAC 校验之前。
def grant_spec : Prop := ∀ approved requested : Bool,
  pairing.pairing_grant approved requested = .ok
    (if approved then .Some requested else .None)

def roster_spec : Prop := ∀ granted revoked : Bool,
  manager.control_allowed granted revoked = .ok (decide (granted = true ∧ revoked = false))

def recheck_spec : Prop := ∀ approved requested revoked : Bool,
  (do
    let record ← pairing.pairing_grant approved requested
    match record with
    | .None => RustM.ok false
    | .Some grant => manager.control_allowed grant revoked) =
  .ok (decide (approved = true ∧ requested = true ∧ revoked = false))

end Pairing.Spec
