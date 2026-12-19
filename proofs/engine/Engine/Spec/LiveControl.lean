import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine.recording

namespace Engine.Spec

-- Larger ranks cannot be undone by a late request. Publication is terminal.
def priority : Phase → Nat
  | .Running => 0
  | .Save => 1
  | .Preserve => 2
  | .Delete => 3
  | .Sealing => 4

def requested : Stop → Nat
  | .Save => 1
  | .Preserve => 2
  | .Delete => 3

def stop_priority : Prop := ∀ (p : Phase) (s : Stop),
  ∃ q, after_stop p s = .ok q ∧ priority q = max (priority p) (requested s) ∧
    admits_write q = .ok false

def writer_admission : Prop := ∀ p : Phase,
  admits_write p = .ok true ↔ p = .Running

def track_isolation : Prop := ∀ (same : Bool) (held wanted : U8),
  can_share_tracks same held wanted = .ok (decide (same = true ∧ held &&& wanted = 0#u8))

def seal_result : Prop := ∀ (p : Phase) (busy media : Bool),
  decide_seal p busy media = .ok
    (if priority p ≥ 2 then .Cancel else if busy then .Busy else if media then .Publish
     else if priority p = 0 then .Empty else .Cancel)

-- After the winning publish, even a late delete cannot reopen the run.
def sealed_terminal : Prop := ∀ (s : Stop) (busy media : Bool),
  (do
    let next ← after_stop .Sealing s
    decide_seal next busy media) = RustM.ok .Cancel

end Engine.Spec
