import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine segment_coordinator

namespace Engine.Spec

def hint_spec : Prop := ∀ proven useful : Usize,
  ∃ n, beneficial_hint_scale proven useful = .ok n ∧ n.val = min proven.val useful.val

def cap_spec : Prop := ∀ (requested : Usize) (cap : I32),
  ∃ n, intercept.cap_connections requested cap = .ok n ∧
    n.val = if cap.val ≤ 0 then requested.val else min (max 1 requested.val) cap.val.toNat

-- 即使剩余数为零，并发配置也保留一个槽位；不代表会派发空任务。
def ed2k_spec : Prop := ∀ (count : I32) (left : Usize),
  ∃ n, ed2k.ed2k_concurrency count left = .ok n ∧
    n.val = min (max 1 left.val) (if count.val ≤ 0 then 4 else min 8 count.val.toNat)

def hls_spec : Prop := ∀ (count : I32) (left : Usize),
  ∃ n, hls_downloader.hls_concurrency count left = .ok n ∧
    n.val = min (max 1 left.val) (if count.val ≤ 0 then 8 else min 16 count.val.toNat)

def buffer_spec : Prop := ∀ left : I64,
  buf_writer_capacity_for_segment left = .ok
    (if left.val < 4194304 then 262144#usize else
     if left.val < 33554432 then 524288#usize else 1048576#usize)

def nodes_spec : Prop := ∀ (bytes : I64) (cap : I32),
  ∃ n, cdn.auto_max_nodes bytes cap = .ok n ∧
    n.val = min (max 2 cap.val.toNat) (if bytes.val < 33554432 then 2 else
      if bytes.val < 268435456 then 3 else if bytes.val < 1073741824 then 4 else 6)

-- 串接实际的 SYS 快放判定和重试预算。普通 HTTP 错误保持完整预算。
def retry_spec : Prop := ∀ pinned fallback openEnded plain transport : Bool,
  (do
    let fast ← sys_fast_release fallback openEnded plain
    segment_retry_budget pinned fast transport) =
  RustM.ok (if pinned ∨ (fallback ∧ ¬openEnded ∧ ¬plain ∧ transport) then 2#u32 else 5#u32)

end Engine.Spec
