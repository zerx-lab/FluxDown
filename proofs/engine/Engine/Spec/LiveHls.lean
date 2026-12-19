import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine hls_downloader.live_resume

namespace Engine.Spec

-- 解析后的断点与当前清单共同决定适配器。None 是拒绝，不可回退到点播。
def hls_mode_spec : Prop := ∀ (saved : Checkpoint) (rolling : Bool),
  recording_mode saved rolling = .ok (match saved with
    | .Fresh => .Some rolling
    | .Live .. => .Some true
    | .Vod => if rolling then .None else .Some false
    | .Legacy .. => if rolling then .Some true else .None)

-- 对每个真实父段，跳过前缀后留下的恰好是绝对序号不早于本轨游标的段。
-- 用自然数表达半开窗的右端点，包含空窗、完全过时和 u64 边界。
def hls_window_spec : Prop := ∀ (next : core.option.Option U64) (first count : U64),
  let cursor := match next with
    | .None => first.val
    | .Some n => n.val
  ∃ covered missed regressed,
    live_window next first count = .ok (covered, missed, regressed) ∧
    covered.val ≤ count.val ∧ missed.val = first.val - cursor ∧
    (regressed = true ↔ first.val + count.val < cursor) ∧
    ∀ i : Nat, i < count.val → (covered.val ≤ i ↔ cursor ≤ first.val + i)

-- 在本轨待处理的后缀内，清单 GAP 或插件剔除均不发出媒体请求。
def hls_request_spec : Prop := ∀ (gap dropped : Bool),
  request_segment gap dropped = .ok (decide (gap = false ∧ dropped = false))

-- 仅没有未解决的获取失败时才允许持久跳过尾段；失败后的推进只属于本次运行。
def hls_tail_spec : Prop := ∀ (saved attempted : core.option.Option U64) (last : U64),
  let cursor := match attempted with
    | .Some n => n.val
    | .None => match saved with
      | .Some n => n.val
      | .None => 0
  tail_action saved attempted last = .ok
    (if last.val < cursor then .Unchanged else
      match attempted with
      | .None => .CommitSkip
      | .Some _ => .AttemptOnly)

end Engine.Spec
