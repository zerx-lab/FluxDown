import Delivery.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_protocol event

namespace Delivery

-- The frames are the covered intervals (previous, sequence], newest first.
inductive Accepted : U64 → List (U64 × U64) → U64 → Prop where
  | empty (c) : Accepted c [] c
  | step {start cursor seq prev frames}
      (prior : Accepted start frames cursor)
      (ok : classify_frame true cursor seq prev = .ok .Accept) :
      Accepted start ((prev, seq) :: frames) seq

def coverageStartValue (sequence : U64) (previous : core.option.Option U64) : Nat :=
  match previous with
  | .None => sequence.val - 1
  | .Some left => left.val

structure ReplayFrame where
  sameEpoch : Bool
  sequence : U64
  previous : core.option.Option U64

structure ReplayResult where
  cursor : U64
  spans : List (U64 × U64)
  -- A nonempty suffix starts at the frame that requires a new snapshot.
  pending : List ReplayFrame

-- A snapshot epoch stays fixed until this replay completes or requests resync.
noncomputable def replayFrames (cursor : U64) (spans : List (U64 × U64)) :
    List ReplayFrame → RustM ReplayResult
  | [] => .ok ⟨cursor, spans, []⟩
  | frame :: rest => do
      let (verdict, next) ← frame_step frame.sameEpoch cursor frame.sequence frame.previous
      match verdict with
      | .Skip => replayFrames next spans rest
      | .Accept =>
        let left ← coverage_start frame.sequence frame.previous
        replayFrames next ((left, next) :: spans) rest
      | .Resync => .ok ⟨next, spans, frame :: rest⟩

-- Independent numeric rules for the prefix processed before resync or end of input.
inductive ReplayPrefix : U64 → List (U64 × U64) → List ReplayFrame →
    U64 → List (U64 × U64) → Prop where
  | empty {cursor spans} : ReplayPrefix cursor spans [] cursor spans
  | skipped {cursor spans frame rest finish applied}
      (same : frame.sameEpoch = true) (old : frame.sequence.val ≤ cursor.val)
      (tail : ReplayPrefix cursor spans rest finish applied) :
      ReplayPrefix cursor spans (frame :: rest) finish applied
  | accepted {cursor spans frame rest left finish applied}
      (same : frame.sameEpoch = true)
      (left_eq : left.val = coverageStartValue frame.sequence frame.previous)
      (covers : left.val ≤ cursor.val) (advances : cursor.val < frame.sequence.val)
      (tail : ReplayPrefix frame.sequence ((left, frame.sequence) :: spans) rest finish applied) :
      ReplayPrefix cursor spans (frame :: rest) finish applied

end Delivery
