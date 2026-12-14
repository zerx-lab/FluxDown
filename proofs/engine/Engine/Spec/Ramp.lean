import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine segment_coordinator

namespace Engine.Spec

-- 预算耗尽或在冷却中持续劣化时直接硬冻结，不会立即重启扩容。
def freeze_spec : Prop := ∀ used : U32,
  freeze_verdict_next_state used = .ok
    (if used.val < 6 then .Soft 0#u32 15#u32 0#u32 else .Hard)

def shrink_spec : Prop := ∀ (state : FreezeState) (used : U32),
  sustained_shrink_next_state state used = .ok
    (match state with
     | .Active => if used.val < 6 then .Soft 0#u32 15#u32 0#u32 else .Hard
     | _ => .Hard)

-- 首次失败回滚并加倍冷却。计数器和冷却在 u32 上饱和，不会绕回零。
def probe_spec : Prop := ∀ (v : RampVerdict) (attempts cooldown : U32),
  match v with
  | .Improved => soft_probe_eval_transition v attempts cooldown = .ok (.Active, false)
  | .Collapse => soft_probe_eval_transition v attempts cooldown = .ok (.Hard, true)
  | .Freeze => if attempts.val = 0 then
      ∃ wait, soft_probe_eval_transition v attempts cooldown = .ok (.Soft 0#u32 wait 1#u32, true) ∧
        wait.val = min (2^32 - 1) (2 * cooldown.val)
    else soft_probe_eval_transition v attempts cooldown = .ok (.Hard, true)

-- 可用槽位、预算和冷却均满足才准入。任一否决项单独成立就必须拒绝。
def eligibility_spec : Prop := ∀ (s : FreezeState) (tail ranged serial sensitive : Bool)
    (strikes : U32) (alive allowed cap : Usize) (used : U32),
  ∃ ready, soft_probe_ready s tail ranged serial sensitive strikes alive allowed cap used = .ok ready ∧
    (ready = true ↔
      (match s with
       | .Soft ticks wait attempts => wait.val ≤ ticks.val ∧ attempts.val < 2
       | _ => False) ∧
      tail = false ∧ ranged = true ∧ serial = false ∧ sensitive = false ∧
      strikes.val = 0 ∧ allowed.val ≤ alive.val ∧ allowed.val < cap.val ∧ used.val < 6)

end Engine.Spec
