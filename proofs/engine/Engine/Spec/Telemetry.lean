import Engine.Extraction
import Policy

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine cdn

namespace Engine.Spec

-- 开转关必须发起清理，其他三种转换不清队列。
def discard_spec : Prop := ∀ was enabled : Bool,
  discard_on_change was enabled = .ok (decide (was = true ∧ enabled = false))

-- manager 初筛后，PAC 或站点规则可收紧路由，不得重新开启已拒绝的功能。
def route_spec : Prop := ∀ multi crowd direct ignoreTls finalDirect : Bool,
  (do
    let (m, c) ← task_routes multi crowd direct ignoreTls
    task_routes m c finalDirect false) =
  .ok (if direct && !ignoreTls && finalDirect then (multi, crowd) else (false, false))

def aggregation_spec : Prop := ∀ multi crowd ranged : Bool,
  aggregation_requested multi crowd ranged = .ok (decide (ranged = true ∧ (multi = true ∨ crowd = true)))

-- 跟随重定向后的响应才能提供 SYS 对端。租约必须直连、无绑定网卡且样本有效。
def sys_peer_spec : Prop := ∀ sys https : Bool,
  sys_peer_allowed sys https = .ok (decide (sys = true ∧ https = true))

def sys_sample_spec : Prop := ∀ (node : Usize) (direct link : Bool) (bytes : U64) (timed : Bool),
  node_pool.sys_sample_allowed node direct link bytes timed = .ok
    (decide (node.val = 0 ∧ direct = true ∧ link = false ∧ 262144 ≤ bytes.val ∧ timed = true))

-- 同一 SYS 样本须通过任务出口与响应对端两层检查。其余样本质量规则只会进一步收紧。
def crowd_policy_spec : Prop := ∀ (s : Policy.Crowd) (multi enabled direct ignoreTls sys https : Bool),
  (do
    let (_, permitted) ← task_routes multi enabled direct ignoreTls
    let peer ← sys_peer_allowed sys https
    RustM.ok (if permitted && peer then min (s.pending + 1) 256 else if enabled then s.pending else 0)) =
  .ok (Policy.crowdStep s enabled direct https (!ignoreTls && sys)).pending

end Engine.Spec
