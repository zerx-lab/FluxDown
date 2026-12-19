import Engine.Spec.LiveDurability

namespace Engine
open Durability

theorem watermark_safe : Spec.watermark_safe := by
  intro a b initial trace
  induction trace with
  | nil => exact initial
  | next event _ permit ih =>
    rcases ih with ⟨h, h', h''⟩
    cases event with
    | checkpoint applied => cases applied <;> simp_all [valid, step, permitted]
    | reopen verified => cases verified <;> simp [valid, step, h, h', h'']
    | write _ => exact ⟨h, h', h''.trans (Nat.le_add_right _ _)⟩
    | sync => exact ⟨h.trans h', le_rfl, h''⟩
    | flush => exact ⟨h, h'.trans h'', le_rfl⟩
    | crash _ => simp [valid, step, h, h']

theorem unknown_commit : Spec.unknown_commit := by
  intro d applied n _
  cases applied <;> exact ⟨rfl, rfl, rfl⟩

theorem unsynced_counterexample : Spec.unsynced_counterexample := by
  exact ⟨⟨0, 0, 0, 0⟩, ⟨le_rfl, le_rfl, le_rfl⟩, fun h => Nat.not_succ_le_zero 0 h.1⟩

theorem unflushed_counterexample : Spec.unflushed_counterexample := by
  refine ⟨⟨0, 0, 0, 0⟩, ?_⟩
  simp [valid, permitted, step]

end Engine
