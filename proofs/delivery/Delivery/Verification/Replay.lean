import Delivery.Verification.Frames

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_protocol event

namespace Delivery

theorem coverage_spec {start finish : U64} {frames : List (U64 × U64)}
    (history : Accepted start frames finish) :
    start.val + frames.length ≤ finish.val ∧
    ∀ k : Nat, start.val < k → k ≤ finish.val →
      ∃ span ∈ frames, span.1.val < k ∧ k ≤ span.2.val := by
  induction history with
  | empty => simp
  | @step cursor seq prev frames _ ok ih =>
    obtain ⟨_, left, right⟩ := (frame_spec _ _ _ _).1.mp ok
    constructor
    · simp only [List.length_cons]; omega
    · intro k afterStart beforeEnd
      by_cases h : k ≤ cursor.val
      · obtain ⟨span, mem, cover⟩ := ih.2 k afterStart h
        exact ⟨span, List.mem_cons_of_mem _ mem, cover⟩
      · exact ⟨(prev, seq), List.mem_cons_self, lt_of_le_of_lt left (by omega), beforeEnd⟩

theorem replay_trace_spec : Spec.replay_trace_spec := by
  intro frames start cursor spans history
  have step := frame_step_spec
  unfold Spec.frame_step_spec at step
  induction frames generalizing cursor spans with
  | nil => exact ⟨⟨cursor, spans, []⟩, rfl, ⟨[], rfl, .empty⟩, history, trivial⟩
  | cons frame pending ih =>
    obtain ⟨left, normalized, left_val⟩ := normalization_spec frame.sequence frame.previous
    have verdicts := frame_spec frame.sameEpoch cursor frame.sequence left
    by_cases skips : frame.sameEpoch = true ∧ frame.sequence.val ≤ cursor.val
    · obtain ⟨result, done, ⟨processed, input_eq, trace⟩, kept, stop⟩ :=
        @ih cursor spans history
      refine ⟨result, ?_, ⟨frame :: processed, ?_, .skipped skips.1 skips.2 trace⟩, kept, stop⟩
      · simpa [replayFrames, step, skips.1, skips.2] using done
      · exact congrArg (List.cons frame) input_eq
    · by_cases accept : frame.sameEpoch = true ∧
        coverageStartValue frame.sequence frame.previous ≤ cursor.val ∧
        cursor.val < frame.sequence.val
      · have covers : left.val ≤ cursor.val := by simpa [left_val] using accept.2.1
        have verdict := verdicts.1.mpr ⟨accept.1, covers, accept.2.2⟩
        obtain ⟨result, done, ⟨processed, input_eq, trace⟩, kept, stop⟩ :=
          @ih frame.sequence ((left, frame.sequence) :: spans)
            (.step history (by simpa only [accept.1] using verdict))
        refine ⟨result, ?_, ⟨frame :: processed, ?_, ?_⟩, kept, stop⟩
        · simpa [replayFrames, step, accept.1, not_le.mpr accept.2.2,
            accept.2.1, normalized] using done
        · exact congrArg (List.cons frame) input_eq
        · exact .accepted accept.1 left_val covers accept.2.2 trace
      · have reason : frame.sameEpoch = false ∨
            (cursor.val < frame.sequence.val ∧
              cursor.val < coverageStartValue frame.sequence frame.previous) := by
          by_cases same : frame.sameEpoch = true
          · have advances := Nat.lt_of_not_ge (fun old => skips ⟨same, old⟩)
            exact Or.inr ⟨advances, Nat.lt_of_not_ge (fun covers => accept ⟨same, covers, advances⟩)⟩
          · left
            cases h : frame.sameEpoch <;> simp_all
        have verdict := verdicts.2.2.mpr (by simpa [left_val] using reason)
        refine ⟨⟨cursor, spans, frame :: pending⟩, ?_, ⟨[], rfl, .empty⟩, history, ?_⟩
        · rcases reason with changed | ⟨advances, gap⟩
          · simp [replayFrames, step, changed]
          · cases same : frame.sameEpoch <;>
              simp [replayFrames, step, same, not_le.mpr advances, not_le.mpr gap]
        · exact ⟨reason, left, normalized, verdict⟩

end Delivery
