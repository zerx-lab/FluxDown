import Engine.Spec.Consent

namespace Engine

theorem evidence_spec : Spec.evidence_spec := by
  intro enabled privateTorrent cloud
  cases enabled <;> cases privateTorrent <;> cases cloud <;> rfl

end Engine
