import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine

namespace Engine.Spec

-- 只有排空写者且已存在媒体的自然结束或显式保存才有资格发布。
def recording_seal_spec : Prop := ∀ (phase : recording.Phase) (busy media : Bool),
  recording.decide_seal phase busy media = .ok recording.Decision.Publish ↔
    (phase = .Running ∨ phase = .Save) ∧ busy = false ∧ media = true

-- 仅已完成任务可认领成品。
def ownership_spec : Prop := ∀ s : I32,
  download_manager.task_owns_final_file s = .ok (decide (s.val = 3))

-- 负数立即清理，零永久保留，正数按天封顶。
def retention_spec : Prop := ∀ x : I32,
  ∃ n, download_manager.normalize_retention_days x = .ok n ∧
    n.val = max (-1) (min x.val 3650)

def disk_spec : Prop := ∀ (total verified : U64) (allocated : core.option.Option U64),
  ∃ n, ed2k.remaining_disk_bytes total verified allocated = .ok n ∧
    n.val = total.val - max verified.val (match allocated with
      | .None => 0
      | .Some a => a.val)

-- 任意索引（含越界），结果等于在自然数上算出两端点后截到文件长度。
def span_spec : Prop := ∀ i total size : U64,
  ∃ l r, ed2k.hash.part_span i total size = .ok (l, r) ∧
    l.val = min (i.val * size.val) total.val ∧
    r.val = min ((i.val + 1) * size.val) total.val

-- 相邻索引按同一块长划分，既不留空隙，也不重复写入。无需对末块或空文件另加前提。
def adjacent_spec : Prop := ∀ (i j total size : U64) (_ : j.val = i.val + 1),
  ∃ l mid r, ed2k.hash.part_span i total size = .ok (l, mid) ∧
    ed2k.hash.part_span j total size = .ok (mid, r) ∧
    l.val ≤ mid.val ∧ mid.val ≤ r.val ∧ r.val ≤ total.val

def single_block_spec : Prop := ∀ total size : U64,
  ed2k.hash.is_single_block total size = .ok (decide (total.val < size.val))

end Engine.Spec
