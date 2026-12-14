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

-- Rust 要求反向区间 panic，合法区间返回闭区间内的截断值。
theorem scalar_clamp {ty} (x lo hi : UScalar ty) :
    mkUOrd.clamp x lo hi =
      if hi.val < lo.val then .fail .panic
      else .ok (if x.val ≤ lo.val then lo else if x.val ≤ hi.val then x else hi) := by
  unfold cmp.Ord.clamp
  rcases lt_trichotomy lo.val hi.val with h | h | h
  · have c : mkUOrd.cmp lo hi = .ok .Less := by simp [mkUOrd, compare_lt_iff_lt.mpr h]
    simp [c, not_lt.mpr h.le]
    split_ifs <;> simp_all
    omega
  · have c : mkUOrd.cmp lo hi = .ok .Equal := by simp [mkUOrd, h]
    rw [c]
    simp [UScalar.eq_of_val_eq h]
    split_ifs <;> simp_all
  · have c : mkUOrd.cmp lo hi = .ok .Greater := by simp [mkUOrd, compare_gt_iff_gt.mpr h]
    simp [c, h]

theorem signed_clamp {ty} (x lo hi : IScalar ty) :
    mkIOrd.clamp x lo hi =
      if hi.val < lo.val then .fail .panic
      else .ok (if x.val ≤ lo.val then lo else if x.val ≤ hi.val then x else hi) := by
  unfold cmp.Ord.clamp
  rcases lt_trichotomy lo.val hi.val with h | h | h
  · have c : mkIOrd.cmp lo hi = .ok .Less := by simp [mkIOrd, compare_lt_iff_lt.mpr h]
    simp [c, not_lt.mpr h.le]
    split_ifs <;> simp_all
    omega
  · have c : mkIOrd.cmp lo hi = .ok .Equal := by simp [mkIOrd, h]
    rw [c]
    simp [IScalar.eq_of_val_eq h]
    split_ifs <;> simp_all
  · have c : mkIOrd.cmp lo hi = .ok .Greater := by simp [mkIOrd, compare_gt_iff_gt.mpr h]
    simp [c, h]

end CoreModels.core
