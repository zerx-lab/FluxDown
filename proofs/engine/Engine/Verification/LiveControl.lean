import Engine.Spec.LiveControl

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine.recording

namespace Engine

theorem stop_priority : Spec.stop_priority := by
  intro p s
  cases p <;> cases s <;> simp [after_stop, Spec.priority, Spec.requested, admits_write]

theorem writer_admission : Spec.writer_admission := by
  intro p
  cases p <;> simp [admits_write]

theorem track_isolation : Spec.track_isolation := by
  intro same held wanted
  cases same <;> simp [can_share_tracks, lift]

theorem seal_result : Spec.seal_result := by
  intro p busy media
  cases p <;> cases busy <;> cases media <;> rfl

theorem sealed_terminal : Spec.sealed_terminal := by
  intro s busy media
  simp [after_stop, decide_seal]

end Engine
