import Runtime.Extraction

open Aeneas Aeneas.Std

-- 已完成（3）是唯一丢弃分段图和传输读数的状态，包括未知状态在内的其他值均保留。
theorem runtime_retained_spec (status : I32) :
    fluxdown_protocol.event.runtime_retained status =
      RustM.ok (if status = 3#i32 then false else true) := by
  by_cases h : status = 3#i32 <;> simp [fluxdown_protocol.event.runtime_retained, h]
