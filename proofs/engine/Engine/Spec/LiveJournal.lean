import Engine.Extraction

-- One task and one delivery. An operation identifies the task, UUID and
-- serialized intent. File equality includes all sidecars. The writer lease,
-- atomic SQL comparisons and trustworthy file proofs are assumptions.
namespace Engine.Journal

inductive State where
  | ready
  | authorized (op : Nat)
  | publishing (op : Nat)
  | isolated (op : Nat)
  | landed (op : Nat)
  | retired
  deriving DecidableEq

inductive Event where
  | beginDelivery (op : Nat) (sealedRun unfinished inputsSynced dirsSynced : Bool)
  | publish (op : Nat)
  | acknowledge (op : Nat) (unfinished artifactsSynced : Bool)
  | retire (op : Nat) (complete sameLocation sameFiles dirsSynced : Bool)
  | restart
  deriving DecidableEq

-- Only a successful intent barrier hands a Delivery to the publisher. All of
-- authorized, publishing and isolated have the same durable Intent. Restart
-- loses the in-memory token; it cannot reconstruct one from the journal.
def advance : State → Event → State
  | .ready, .beginDelivery op true true true dirs => if dirs then .authorized op else .isolated op
  | .authorized old, .publish op => if old = op then .publishing old else .authorized old
  | .publishing old, .acknowledge op unfinished synced =>
    if old ≠ op then .publishing old
    else if unfinished && synced then .landed old else .isolated old
  | .landed old, .retire op true true true true => if old = op then .retired else .landed old
  | .authorized op, .restart | .publishing op, .restart => .isolated op
  | s, _ => s

def consumed (op : Nat) (s : State) : Prop :=
  s = .publishing op ∨ s = .isolated op ∨ s = .landed op ∨ s = .retired

end Engine.Journal

namespace Engine.Spec
open Engine.Journal

def no_republication : Prop := ∀ (op : Nat) (events : List Event) (another : Nat),
  let after := events.foldl advance (.publishing op)
  consumed op after ∧ advance after (.publish another) = after

def publication_guard : Prop := ∀ (s : State) (op : Nat),
  advance s (.publish op) ≠ s ↔ s = .authorized op

def receipt_guard : Prop := ∀ (old op : Nat) (unfinished synced : Bool),
  advance (.publishing old) (.acknowledge op unfinished synced) = .landed old ↔
    old = op ∧ unfinished = true ∧ synced = true

def retirement_guard : Prop := ∀ (s : State) (event : Event), s ≠ .retired →
  (advance s event = .retired ↔ ∃ op, s = .landed op ∧ event = .retire op true true true true)

def restart_isolation : Prop := ∀ (op : Nat) (events : List Event),
  (events.foldl advance (advance (.authorized op) .restart) = .isolated op) ∧
  (events.foldl advance (advance (.publishing op) .restart) = .isolated op) ∧
  (events.foldl advance (advance .ready (.beginDelivery op true true true false)) = .isolated op)

def begin_guard : Prop := ∀ (s : State) (op : Nat) (authorized pending synced dirs : Bool),
  let next := advance s (.beginDelivery op authorized pending synced dirs)
  (next ≠ s ↔ s = .ready ∧ authorized = true ∧ pending = true ∧ synced = true) ∧
  (s = .ready → (next = .authorized op ↔
    authorized = true ∧ pending = true ∧ synced = true ∧ dirs = true))

end Engine.Spec
