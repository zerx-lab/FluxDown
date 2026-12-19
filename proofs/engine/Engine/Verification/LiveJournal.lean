import Engine.Spec.LiveJournal

namespace Engine
open Journal

private theorem retains_owner (op : Nat) (s : State) (event : Event)
    (h : consumed op s) : consumed op (advance s event) := by
  rcases h with rfl | rfl | rfl | rfl <;> unfold advance
  all_goals repeat' split
  all_goals simp_all [consumed]

theorem no_republication : Spec.no_republication := by
  intro op events another
  have invariant : ∀ s, consumed op s → consumed op (events.foldl advance s) := by
    induction events with
    | nil => exact fun _ h => h
    | cons e _ ih => exact fun s h => ih _ (retains_owner op s e h)
  have h := invariant (.publishing op) (.inl rfl)
  refine ⟨h, ?_⟩
  generalize events.foldl advance (.publishing op) = s at *
  rcases h with rfl | rfl | rfl | rfl <;> rfl

theorem publication_guard : Spec.publication_guard := by
  intro s op
  cases s <;> simp [advance]

theorem receipt_guard : Spec.receipt_guard := by
  intro old op unfinished synced
  by_cases same : old = op <;> cases unfinished <;> cases synced <;> simp [advance, same]

theorem retirement_guard : Spec.retirement_guard := by
  intro s event fresh
  constructor
  · unfold advance
    split <;> simp_all
    all_goals repeat' split
    all_goals simp_all
  · rintro ⟨op, rfl, rfl⟩
    simp [advance]

theorem restart_isolation : Spec.restart_isolation := by
  intro op events
  have closed : events.foldl advance (.isolated op) = .isolated op := by
    induction events with
    | nil => rfl
    | cons e _ ih => simpa [advance] using ih
  exact ⟨closed, closed, closed⟩

theorem begin_guard : Spec.begin_guard := by
  intro s op authorized pending synced dirs
  cases s <;> cases authorized <;> cases pending <;> cases synced <;> cases dirs <;> simp [advance]

end Engine
