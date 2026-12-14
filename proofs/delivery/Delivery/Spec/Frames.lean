import Delivery.Invariants.Frames

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_protocol event

namespace Delivery.Spec

-- previous 是规范化后的左开端点。包括畸形区间、重复帧和换代后的旧序号。
def frame_spec : Prop :=
  ∀ (same : Bool) (cursor seq prev : U64),
    (classify_frame same cursor seq prev = .ok .Accept ↔
      same = true ∧ prev.val ≤ cursor.val ∧ cursor.val < seq.val) ∧
    (classify_frame same cursor seq prev = .ok .Skip ↔
      same = true ∧ seq.val ≤ cursor.val) ∧
    (classify_frame same cursor seq prev = .ok .Resync ↔
      same = false ∨ (cursor.val < seq.val ∧ cursor.val < prev.val))

-- 实际消费端的一步，包括缺省端点、换代优先级和游标的提交。
def frame_step_spec : Prop :=
  ∀ (same : Bool) (cursor seq : U64) (prev : core.option.Option U64),
    frame_step same cursor seq prev = .ok
      (if same then
        if seq.val ≤ cursor.val then (.Skip, cursor)
        else if coverageStartValue seq prev ≤ cursor.val then (.Accept, seq)
        else (.Resync, cursor)
      else (.Resync, cursor))

-- 合并帧可跨越快照。游标推进后，同一帧及更早的帧都不会被二次应用。
def replay_spec : Prop :=
  ∀ (cursor seq prev older left : U64),
    classify_frame true cursor seq prev = .ok .Accept → older.val ≤ seq.val →
    cursor.val < seq.val ∧ classify_frame true seq older left = .ok .Skip

-- 对任意长度的已接受序列，快照后的每个序号均由至少一个实际区间覆盖。
def coverage_spec : Prop :=
  ∀ {start finish : U64} {frames : List (U64 × U64)},
    Accepted start frames finish → start.val + frames.length ≤ finish.val ∧
    ∀ k : Nat, start.val < k → k ≤ finish.val →
      ∃ span ∈ frames, span.1.val < k ∧ k ≤ span.2.val

-- A resync stops before the rejected frame and leaves the entire suffix pending.
def replay_trace_spec : Prop :=
  ∀ (frames : List ReplayFrame) {start cursor : U64} {spans : List (U64 × U64)},
    Accepted start spans cursor →
    ∃ result, replayFrames cursor spans frames = .ok result ∧
      (∃ processed, frames = processed ++ result.pending ∧
        ReplayPrefix cursor spans processed result.cursor result.spans) ∧
      Accepted start result.spans result.cursor ∧
      (match result.pending with
       | [] => True
       | frame :: _ =>
         (frame.sameEpoch = false ∨
           (result.cursor.val < frame.sequence.val ∧
             result.cursor.val < coverageStartValue frame.sequence frame.previous)) ∧
         ∃ left, coverage_start frame.sequence frame.previous = .ok left ∧
           classify_frame frame.sameEpoch result.cursor frame.sequence left = .ok .Resync)

end Delivery.Spec
