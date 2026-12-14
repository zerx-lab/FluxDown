module
public import Aeneas
public import CoreModels
@[expose] public section

open Aeneas Aeneas.Std

-- hax-lean v0.3.41 exposes Ord.cmp but omits these default methods.
-- Model Rust's tie breaking (min keeps the first, max the second) and panic.
namespace CoreModels.core.cmp.Ord

variable {α : Type}

def min (ord : CoreModels.core.cmp.Ord α) (x y : α) : RustM α := do
  let c ← ord.cmp x y
  match c with
  | .Greater => RustM.ok y
  | _ => RustM.ok x

def max (ord : CoreModels.core.cmp.Ord α) (x y : α) : RustM α := do
  let c ← ord.cmp x y
  match c with
  | .Greater => RustM.ok x
  | _ => RustM.ok y

def clamp (ord : CoreModels.core.cmp.Ord α) (x lo hi : α) : RustM α := do
  let c ← ord.cmp lo hi
  match c with
  | .Greater => .fail .panic
  | _ => do
    let z ← ord.max x lo
    ord.min z hi

end CoreModels.core.cmp.Ord

namespace CoreModels.core

@[simp] theorem scalar_min {ty} (x y : UScalar ty) :
    mkUOrd.min x y = .ok (if x.val ≤ y.val then x else y) := by
  unfold cmp.Ord.min mkUOrd
  rcases lt_trichotomy x.val y.val with h | h | h
  · simp [compare_lt_iff_lt.mpr h, h.le]
  · simp [h]
  · simp [compare_gt_iff_gt.mpr h, not_le.mpr h]

@[simp] theorem scalar_max {ty} (x y : UScalar ty) :
    mkUOrd.max x y = .ok (if x.val ≤ y.val then y else x) := by
  unfold cmp.Ord.max mkUOrd
  rcases lt_trichotomy x.val y.val with h | h | h
  · simp [compare_lt_iff_lt.mpr h, h.le]
  · simp [h]
  · simp [compare_gt_iff_gt.mpr h, not_le.mpr h]

@[simp] theorem signed_min {ty} (x y : IScalar ty) :
    mkIOrd.min x y = .ok (if x.val ≤ y.val then x else y) := by
  unfold cmp.Ord.min mkIOrd
  rcases lt_trichotomy x.val y.val with h | h | h
  · simp [compare_lt_iff_lt.mpr h, h.le]
  · simp [h]
  · simp [compare_gt_iff_gt.mpr h, not_le.mpr h]

@[simp] theorem signed_max {ty} (x y : IScalar ty) :
    mkIOrd.max x y = .ok (if x.val ≤ y.val then y else x) := by
  unfold cmp.Ord.max mkIOrd
  rcases lt_trichotomy x.val y.val with h | h | h
  · simp [compare_lt_iff_lt.mpr h, h.le]
  · simp [h]
  · simp [compare_gt_iff_gt.mpr h, not_le.mpr h]

end CoreModels.core
