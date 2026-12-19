import Engine.Extraction

-- Abstract I/O boundaries of recording/store.rs. Sizes are bytes. Committed
-- metadata is atomic; sync guarantees the prefix, not an unsynced tail. A
-- missing, replaced or truncated file is handled separately by open_prefix.
namespace Engine.Durability

structure Disk where
  committed : Nat
  synced : Nat
  flushed : Nat
  visible : Nat

inductive Event where
  | write (n : Nat)
  | flush
  | sync
  | checkpoint (bindingMatches : Bool)
  | crash (survivingTail : Nat)
  | reopen (identityAndPrefixVerified : Bool)

def step (d : Disk) : Event → Disk
  | .write n => { d with visible := d.visible + n }
  | .flush => { d with flushed := d.visible }
  | .sync => { d with synced := d.flushed }
  | .checkpoint true => { d with committed := d.visible }
  | .checkpoint false => d
  | .crash n =>
    let kept := min d.flushed (d.synced + n)
    { d with flushed := kept, visible := kept }
  | .reopen true => ⟨d.committed, d.committed, d.committed, d.committed⟩
  | .reopen false => d

-- append calls commit only after sync_data. A cursor-only skip changes no
-- size. For an unknown DB result either CAS outcome is possible on restart.
def permitted (d : Disk) : Event → Prop
  | .checkpoint true => d.synced = d.visible
  | _ => True

def valid (d : Disk) : Prop :=
  d.committed ≤ d.synced ∧ d.synced ≤ d.flushed ∧ d.flushed ≤ d.visible

inductive Trace : Disk → Disk → Prop where
  | nil (d) : Trace d d
  | next {a b} (e : Event) : Trace a b → permitted b e → Trace a (step b e)

end Engine.Durability

namespace Engine.Spec
open Engine.Durability

def watermark_safe : Prop := ∀ a b, valid a → Trace a b → valid b

def unknown_commit : Prop := ∀ (d : Disk) (applied : Bool) (n : Nat), valid d →
  let after := step (step (step (step d .flush) .sync) (.checkpoint applied)) (.crash n)
  let reopened := step after (.reopen true)
  reopened.visible = (if applied then d.visible else d.committed) ∧
    step reopened (.reopen true) = reopened ∧ step after (.reopen false) = after

def unsynced_counterexample : Prop := ∃ d : Disk, valid d ∧
  ¬valid (step (step (step d (.write 1)) .flush) (.checkpoint true))

def unflushed_counterexample : Prop := ∃ d : Disk, valid d ∧
  let skipped := step (step d (.write 1)) .sync
  ¬permitted skipped (.checkpoint true) ∧
    ¬valid (step (step skipped (.checkpoint true)) (.crash 0))

end Engine.Spec
