import Engine.Spec.Telemetry

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine cdn

namespace Engine

theorem discard_spec : Spec.discard_spec := by
  intro was enabled
  cases was <;> cases enabled <;> rfl

theorem route_spec : Spec.route_spec := by
  intro multi crowd direct ignoreTls finalDirect
  cases multi <;> cases crowd <;> cases direct <;> cases ignoreTls <;> cases finalDirect <;>
    simp [task_routes]

theorem aggregation_spec : Spec.aggregation_spec := by
  intro multi crowd ranged
  cases multi <;> cases crowd <;> cases ranged <;> rfl

theorem sys_peer_spec : Spec.sys_peer_spec := by
  intro sys https
  cases sys <;> cases https <;> rfl

theorem sys_sample_spec : Spec.sys_sample_spec := by
  intro node direct link bytes timed
  have threshold : node_pool.MIN_SAMPLE_BYTES = .ok 262144#u64 := by
    unfold node_pool.MIN_SAMPLE_BYTES
    rfl
  have zero : node = 0#usize ↔ node.val = 0 := by
    constructor
    · rintro rfl; simp
    · intro h; exact UScalar.eq_of_val_eq (by simpa using h)
  cases direct <;> cases link <;> cases timed <;>
    simp [node_pool.sys_sample_allowed, threshold, zero]
  split_ifs <;> simp_all

theorem crowd_policy_spec : Spec.crowd_policy_spec := by
  intro s multi enabled direct ignoreTls sys https
  cases multi <;> cases enabled <;> cases direct <;> cases ignoreTls <;> cases sys <;>
    cases https <;> simp [task_routes, sys_peer_allowed, Policy.crowdStep]

end Engine
