import Delivery.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_protocol event

namespace Delivery.Spec

-- 已完成（3）是唯一丢弃分段图和传输读数的状态，包括未知状态在内的其他值均保留。
def runtime_retained_spec : Prop :=
  ∀ (status : I32), runtime_retained status = .ok (if status = 3#i32 then false else true)

-- 零序号兼容旧端；已有非零序号时只允许严格更新。完成状态独立拦截。
def sample_spec : Prop :=
  ∀ (old next : U64) (status : I32),
    sample_is_stale old next = .ok (decide (old.val ≠ 0 ∧ next.val ≤ old.val)) ∧
    runtime_retained status = .ok (decide (status.val ≠ 3)) ∧
    ((sample_is_stale old next = .ok false ∧ runtime_retained status = .ok true) ↔
      (old.val = 0 ∨ old.val < next.val) ∧ status.val ≠ 3)

end Delivery.Spec
