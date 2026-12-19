import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine.recording.store

namespace Engine.Spec

-- The candidate is not yet a commit. Even an otherwise valid step must be
-- rejected while the preceding write or its acknowledgement is outstanding.
def live_store_spec : Prop := ∀ (old : Position) (pending : Bool) (cursor : U64)
    (batch : core.option.Option (Usize × Usize)),
  let result := advance old pending cursor batch
  if pending = false ∧ old.next.val < cursor.val then
    match batch with
    | .None => result = .ok (.Some ⟨old.units, old.bytes, cursor⟩)
    | .Some (init, media) =>
      let size := init.val + media.val
      if 0 < media.val ∧ size < 2^System.Platform.numBits ∧ size < 2^63 ∧
          old.units.val + 1 < 2^64 ∧ old.bytes.val + (size : Int) < 2^63 then
        ∃ units bytes, result = .ok (.Some ⟨units, bytes, cursor⟩) ∧
          units.val = old.units.val + 1 ∧ bytes.val = old.bytes.val + (size : Int)
      else result = .ok .None
  else result = .ok .None

end Engine.Spec
