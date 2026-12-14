import Pairing.Spec.Control

namespace Pairing

theorem grant_spec : Spec.grant_spec := by
  intro approved requested
  cases approved <;> rfl

theorem roster_spec : Spec.roster_spec := by
  intro granted revoked
  cases granted <;> cases revoked <;> rfl

theorem recheck_spec : Spec.recheck_spec := by
  intro approved requested revoked
  cases approved <;> cases requested <;> cases revoked <;>
    simp [fluxdown_link.pairing.pairing_grant, fluxdown_link.manager.control_allowed]

end Pairing
