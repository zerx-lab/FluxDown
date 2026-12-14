import Host.Spec.Policy

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_agent sync.scope update.automatic

namespace Host

theorem credential_spec : Spec.credential_spec := by
  intro kind opted
  cases kind <;> rfl

theorem credential_step_spec : Spec.credential_step_spec := by
  intro kind old requested
  cases kind <;> cases old <;> cases requested <;> simp [credential_step, credential_allowed]

theorem upload_spec : Spec.upload_spec := by
  intro on login
  cases on <;> cases login <;> rfl

theorem member_spec : Spec.member_spec := by
  intro legacy official unlimited plugin custom
  cases legacy <;> cases official <;> cases unlimited <;> cases plugin <;> cases custom <;>
    simp [cloud.client.member_eligible, update.attach_member_token]

theorem idle_step_spec : Spec.idle_step_spec := by
  intro idle eligible
  cases idle <;> cases eligible <;> simp [idle_step]

theorem task_idle_spec : Spec.task_idle_spec := by
  intro status seeding
  have one : (1#32#iscalar : I32).val = 1 := by rfl
  have eight : (8#32#iscalar : I32).val = 8 := by rfl
  simp [task_idle]
  split_ifs <;> simp
  · split <;> simp_all
    omega
  all_goals omega

theorem candidate_spec : Spec.candidate_spec := by
  intro ready manual desktop declined windows
  cases ready <;> cases manual <;> cases desktop <;> cases declined <;> cases windows <;> rfl

theorem preferences_spec : Spec.preferences_spec := by
  intro optIn autoCheck sameChannel skipped
  cases optIn <;> cases autoCheck <;> cases sameChannel <;> cases skipped <;> rfl

theorem consent_policy_spec : Spec.consent_policy_spec := by
  intro kind opted confirmed
  cases kind <;> rfl

theorem upload_policy_spec : Spec.upload_policy_spec := by
  intro on login pending
  cases on <;> cases login <;> simp [cloud.upload_allowed, Policy.mayUpload]

theorem silent_policy_spec : Spec.silent_policy_spec := by
  intro ready manual desktop declined windows opted autoCheck sameChannel skipped status seeding
  rw [candidate_spec ready manual desktop declined windows,
      preferences_spec opted autoCheck sameChannel skipped, task_idle_spec status seeding]
  simp [Policy.silentInstall]
  apply Bool.eq_iff_iff.mpr
  simp
  tauto

theorem consecutive_idle_spec : Spec.consecutive_idle_spec := by
  intro first second
  cases first <;> cases second <;> simp [idle_step]

end Host
