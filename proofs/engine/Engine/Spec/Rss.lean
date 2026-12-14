import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine rss.schedule

namespace Engine.Spec

-- 站点名额由 actor 串行更新。剩余冷却纳秒取单调时钟的饱和时间差。
def rss_admission_spec : Prop := ∀ (source site : Bool) (remaining : U128),
  (site_admission source site remaining = .ok .Start ↔
    source = false ∧ site = false ∧ remaining.val = 0) ∧
  (site_admission source site remaining = .ok .Busy ↔ source = true ∨ site = true) ∧
  (site_admission source site remaining = .ok .Wait ↔
    source = false ∧ site = false ∧ 0 < remaining.val)

-- 网络回流登记的冷却时长，单位为秒。
def rss_gap_spec : Prop := cooldown_seconds = .ok 1#u64

-- 假设完成回流在单调时刻 finished 释放名额，时钟适配器按这个时刻与
-- 冷却时长计算剩余纳秒。无论调用来自自动轮询还是主动刷新，提前唤醒不能启动。
def rss_after_completion_spec : Prop := ∀ (finished now : Nat) (gap : U64) (remaining : U128),
  cooldown_seconds = .ok gap → remaining.val = finished + gap.val * 1000000000 - now →
  (site_admission false false remaining = .ok .Start ↔ finished + 1000000000 ≤ now)

-- 对全 i64 输入用整数运算定义到期。返回的排序首键是精确到期时间，
-- actor 以订阅位置为同一时刻的次键。
def rss_deadline_spec : Prop := ∀ (now last interval : I64) (enabled fetching : Bool),
  let deadline := last.val + interval.val
  let eligible := enabled = true ∧ fetching = false ∧ deadline ≤ now.val
  (due_deadline now last interval enabled fetching = .ok .None ↔ ¬ eligible) ∧
  (∀ key : I128, due_deadline now last interval enabled fetching = .ok (.Some key) ↔
    eligible ∧ key.val = deadline) ∧
  ∃ result, due_deadline now last interval enabled fetching = .ok result

end Engine.Spec
