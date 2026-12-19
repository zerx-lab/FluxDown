// 在内存中替换真实规格里的常量，要求 Lean 给出反例。语法错、超时都算失败。
const prelude = `
open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
noncomputable section

def mutate (spec target replacement result : Lean.Name) : CommandElabM Unit := do
  let .defnInfo contract ← getConstInfo spec | throwError "expected contract"
  let value := contract.value.replace fun e =>
    if e.isConstOf target then some (mkConst replacement) else none
  if value == contract.value then throwError "unused mutation {target}"
  liftCoreM <| addDecl (.defnDecl { contract with «name» := result, «value» := value, all := [result] })
`;

const delivery = `
open fluxdown_protocol event

def wrongStatus (s : I32) : RustM Bool := .ok (s != 4#i32)
run_cmd mutate \`Delivery.Spec.runtime_retained_spec \`fluxdown_protocol.event.runtime_retained \`wrongStatus \`WrongStatus
example : ¬ WrongStatus := by
  intro h
  have e := h 3#i32
  simp [wrongStatus] at e

def wrongFrame (same : Bool) (cursor seq prev : U64) : RustM FrameVerdict :=
  if same && cursor == seq && prev ≤ cursor then .ok .Accept else classify_frame same cursor seq prev
run_cmd mutate \`Delivery.Spec.frame_spec \`fluxdown_protocol.event.classify_frame \`wrongFrame \`AcceptDuplicate
example : ¬ AcceptDuplicate := by
  intro h
  have e := (h true 1#u64 1#u64 0#u64).2.1.mpr ⟨rfl, le_refl _⟩
  simp [wrongFrame] at e

def commitOnGap (same : Bool) (cursor seq : U64) (prev : core.option.Option U64) :
    RustM (FrameVerdict × U64) := do
  let (verdict, _) ← frame_step same cursor seq prev
  .ok (verdict, seq)
run_cmd mutate \`Delivery.Spec.frame_step_spec \`fluxdown_protocol.event.frame_step \`commitOnGap \`LostGap
example : ¬ LostGap := by
  intro h
  have e := h true 0#u64 2#u64 (.Some 1#u64)
  simp [commitOnGap, frame_step, coverage_start, classify_frame, Delivery.coverageStartValue] at e

theorem trivialProof (s : I32) : runtime_retained s = runtime_retained s := rfl
theorem restrictedProof (s : I32) (_ : s ≠ 3#i32) :
    runtime_retained s = .ok (if s = 3#i32 then false else true) := Delivery.runtime_retained_spec s
-- 此公理仅在隔离的负例中出现。即使命题类型完全正确，也必须拒绝这种证明。
axiom unsupported : Delivery.Spec.runtime_retained_spec
theorem assumedProof : Delivery.Spec.runtime_retained_spec := unsupported
run_cmd do
  for (candidate, reason) in [(\`trivialProof, "contract mismatch"), (\`restrictedProof, "contract mismatch"),
      (\`removedProof, "missing theorem"), (\`assumedProof, "unapproved axiom")] do
    let rejected ← try
      checkContract \`Delivery.Spec.runtime_retained_spec candidate
      pure false
    catch ex =>
      unless (← ex.toMessageData.toString).contains reason do throw ex
      pure true
    unless rejected do throwError "invalid theorem passed: {candidate}"
`;

const engine = `
open fluxdown_engine segment_coordinator

def publishBeforeDrain (phase : recording.Phase) (_ media : Bool) :=
  recording.decide_seal phase false media
run_cmd mutate \`Engine.Spec.recording_seal_spec \`fluxdown_engine.recording.decide_seal \`publishBeforeDrain \`BusyPublish
example : ¬ BusyPublish := by
  intro h
  have drained := ((h .Running true true).mp (by rfl)).2.1
  contradiction

def fetchGap (_ dropped : Bool) :=
  hls_downloader.live_resume.request_segment false dropped
run_cmd mutate \`Engine.Spec.hls_request_spec \`fluxdown_engine.hls_downloader.live_resume.request_segment \`fetchGap \`GapRequest
example : ¬ GapRequest := by
  intro h
  have e := h true false
  simp [fetchGap, hls_downloader.live_resume.request_segment] at e

def acceptConfig (_ : Bool) (_ : U8) (_ : Usize) : RustM (core.option.Option Bool) :=
  .ok (.Some true)
run_cmd mutate \`Engine.Spec.flv_aac_spec \`fluxdown_engine.flv_downloader.parser.aac_sample \`acceptConfig \`ConfigOnly
example : ¬ ConfigOnly := by
  intro h
  have e := h false 0#u8 2#usize
  simp [acceptConfig] at e

def prematureSegment (_ _ : I128) (_ : core.option.Option I128) :
    RustM dash_downloader.live.timeline.Availability := .ok .Ready
run_cmd mutate \`Engine.Spec.dash_availability_spec \`fluxdown_engine.dash_downloader.live.timeline.availability \`prematureSegment \`FutureMedia
example : ¬ FutureMedia := by
  intro h
  have e := h 1#i128 0#i128 .None (by simp)
  simp [prematureSegment] at e

def skipPending (old : recording.store.Position) (_ : Bool) (cursor : U64)
    (batch : core.option.Option (Usize × Usize)) :=
  recording.store.advance old false cursor batch
run_cmd mutate \`Engine.Spec.live_store_spec \`fluxdown_engine.recording.store.advance \`skipPending \`PendingAdvance
example : ¬ PendingAdvance := by
  intro h
  have e := h ⟨0#u64, 0#i64, 0#u64⟩ true 1#u64 .None
  simp [skipPending, recording.store.advance] at e

def omitTail (first last : U64) (_ : U32) :=
  ts_remux.timing.presentation_span first last 0#u32
run_cmd mutate \`Engine.Spec.presentation_span_spec \`fluxdown_engine.ts_remux.timing.presentation_span \`omitTail \`MissingTail
example : ¬ MissingTail := by
  intro h
  have e := h 90#u64 90#u64 30#u32
  have zero := Engine.presentation_span_spec 90#u64 90#u64 0#u32
  simp [omitTail] at e zero
  obtain ⟨n, hn, vn⟩ := zero
  simp [hn, vn] at e

def retainPublisher (s : Engine.Journal.State) (event : Engine.Journal.Event) :=
  match event with
  | .restart => s
  | _ => Engine.Journal.advance s event
run_cmd mutate \`Engine.Spec.restart_isolation \`Engine.Journal.advance \`retainPublisher \`StaleDelivery
example : ¬ StaleDelivery := by
  intro h
  have e := (h 1 [.acknowledge 1 true true]).2.1
  simp [retainPublisher, Engine.Journal.advance] at e

def allowPrivate (on _ cloud : Bool) := bt_guard.events.evidence_allowed on false cloud
run_cmd mutate \`Engine.Spec.evidence_spec \`fluxdown_engine.bt_guard.events.evidence_allowed \`allowPrivate \`PrivateLeak
example : ¬ PrivateLeak := by
  intro h
  have e := h true true false
  simp [allowPrivate, bt_guard.events.evidence_allowed] at e

def proxyLeak (multi crowd direct ignoreTls : Bool) : RustM (Bool × Bool) := do
  let (m, _) ← cdn.task_routes multi crowd direct ignoreTls
  .ok (m, crowd)
run_cmd mutate \`Engine.Spec.route_spec \`fluxdown_engine.cdn.task_routes \`proxyLeak \`SampleProxy
example : ¬ SampleProxy := by
  intro h
  have e := h true true true false false
  simp [proxyLeak, cdn.task_routes] at e

def retainQueue (_ _ : Bool) : RustM Bool := .ok false
run_cmd mutate \`Engine.Spec.discard_spec \`fluxdown_engine.cdn.discard_on_change \`retainQueue \`NoDiscard
example : ¬ NoDiscard := by
  intro h
  have e := h true false
  simp [retainQueue] at e

def insecurePeer (sys _ : Bool) : RustM Bool := .ok sys
run_cmd mutate \`Engine.Spec.sys_peer_spec \`fluxdown_engine.cdn.sys_peer_allowed \`insecurePeer \`HttpSample
example : ¬ HttpSample := by
  intro h
  have e := h true false
  simp [insecurePeer] at e

def ignoreRssCooldown (source site : Bool) (_ : U128) : RustM rss.schedule.SiteAdmission :=
  rss.schedule.site_admission source site 0#u128
run_cmd mutate \`Engine.Spec.rss_admission_spec \`fluxdown_engine.rss.schedule.site_admission \`ignoreRssCooldown \`EarlyRss
example : ¬ EarlyRss := by
  intro h
  have e := (h false false 1#u128).1.mp (by rfl)
  have impossible : (1#u128 : U128).val ≠ 0 := by decide
  exact impossible e.2.2

def rssDueTooEarly (_ _ _ : I64) (_ _ : Bool) : RustM (core.option.Option I128) :=
  .ok (.Some 42#i128)
run_cmd mutate \`Engine.Spec.rss_deadline_spec \`fluxdown_engine.rss.schedule.due_deadline \`rssDueTooEarly \`EarlyRssDeadline
example : ¬ EarlyRssDeadline := by
  intro h
  have e := (h 0#i64 0#i64 42#i64 true false).2.1 42#i128 |>.mp rfl
  have impossible : ¬ (0#i64 : I64).val + (42#i64 : I64).val ≤ (0#i64 : I64).val := by decide
  exact impossible e.1.2.2

def excessiveBudget (p f t : Bool) : RustM U32 := do
  let limit ← segment_retry_budget p f t
  limit + 1#u32
run_cmd mutate \`Engine.Spec.retry_spec \`fluxdown_engine.segment_coordinator.segment_retry_budget \`excessiveBudget \`ExtraRetry
example : ¬ ExtraRetry := by
  intro h
  have e := h true false false false false
  have step : 2#u32 + 1#u32 = RustM.ok 3#u32 := by rfl
  simp [sys_fast_release, excessiveBudget, segment_retry_budget, PINNED_NODE_MAX_RETRIES, step] at e

def panicOnSmall (total size : U64) : RustM Bool :=
  if total < size then .fail .panic else ed2k.hash.is_single_block total size
run_cmd mutate \`Engine.Spec.single_block_spec \`fluxdown_engine.ed2k.hash.is_single_block \`panicOnSmall \`PanicBranch
example : ¬ PanicBranch := by
  intro h
  have e := h 0#u64 1#u64
  simp [panicOnSmall] at e

def uncheckedEnd (i total size : U64) : RustM (U64 × U64) := do
  let start ← core.num.U64.saturating_mul i size
  let stop ← start + size
  core.U64.Insts.CoreCmpOrd.min start total >>= fun l => do
    let r ← core.U64.Insts.CoreCmpOrd.min stop total
    .ok (l, r)
run_cmd mutate \`Engine.Spec.span_spec \`fluxdown_engine.ed2k.hash.part_span \`uncheckedEnd \`Overflow
example : ¬ Overflow := by
  intro h
  obtain ⟨l, r, e, _⟩ := h 18446744073709551615#u64 10#u64 1#u64
  have overflow : 18446744073709551615#u64 + 1#u64 = RustM.fail .panic := by rfl
  have start : core.num.U64.saturating_mul 18446744073709551615#u64 1#u64 =
      RustM.ok 18446744073709551615#u64 := by
    simp [core.num.U64.saturating_mul, rust_primitives.arithmetic.saturating_mul_u64]
    unfold usaturating_mul
    rw [UScalar.max_def]
    rfl
  simp [uncheckedEnd, start, overflow] at e
`;

const host = `
open fluxdown_agent sync.scope

def leakSecrets (_ : CredentialScope) (opted : Bool) : RustM Bool := .ok opted
run_cmd mutate \`Host.Spec.credential_spec \`fluxdown_agent.sync.scope.credential_allowed \`leakSecrets \`ShareAll
example : ¬ ShareAll := by
  intro h
  have e := h .Other true
  simp [leakSecrets] at e

def keepSecrets (kind : CredentialScope) (_ requested : Bool) : RustM (Bool × Bool) := do
  let share ← credential_allowed kind requested
  .ok (share, false)
run_cmd mutate \`Host.Spec.credential_step_spec \`fluxdown_agent.sync.scope.credential_step \`keepSecrets \`NoPurge
example : ¬ NoPurge := by
  intro h
  have e := (h .Rss true false).1
  simp [keepSecrets, credential_allowed] at e

def guestUpload (enabled _ : Bool) : RustM Bool := .ok enabled
run_cmd mutate \`Host.Spec.upload_spec \`fluxdown_agent.cloud.upload_allowed \`guestUpload \`LoggedOut
example : ¬ LoggedOut := by
  intro h
  have e := h true false
  simp [guestUpload] at e

def forwardToken (_ custom : Bool) : RustM Bool := .ok (!custom)
run_cmd mutate \`Host.Spec.member_spec \`fluxdown_agent.update.attach_member_token \`forwardToken \`PluginToken
example : ¬ PluginToken := by
  intro h
  have e := h false true true true false
  simp [forwardToken, cloud.client.member_eligible] at e

def installImmediately (_ eligible : Bool) : RustM (Bool × Bool) := .ok (eligible, false)
run_cmd mutate \`Host.Spec.idle_step_spec \`fluxdown_agent.update.automatic.idle_step \`installImmediately \`OneTick
example : ¬ OneTick := by
  intro h
  have e := h false true
  simp [installImmediately] at e

def ignoreWindows (ready manual desktop declined _ : Bool) :=
  update.automatic.silent_candidate ready manual desktop declined false
run_cmd mutate \`Host.Spec.silent_policy_spec \`fluxdown_agent.update.automatic.silent_candidate \`ignoreWindows \`VisibleInstall
example : ¬ VisibleInstall := by
  intro h
  have e := h true false true false true true true true false 3#i32 0#i32
  simp [ignoreWindows, update.automatic.silent_candidate, update.automatic.silent_preferences,
    Host.task_idle_spec 3#i32 0#i32, Policy.silentInstall] at e

def ignoreSeeding (status _ : I32) := update.automatic.task_idle status 0#i32
run_cmd mutate \`Host.Spec.task_idle_spec \`fluxdown_agent.update.automatic.task_idle \`ignoreSeeding \`SeedIdle
example : ¬ SeedIdle := by
  intro h
  have e := h 3#i32 8#i32
  simp [ignoreSeeding, Host.task_idle_spec 3#i32 0#i32] at e
`;

const pairing = `
open fluxdown_link

def grantAll (approved _ : Bool) := pairing.pairing_grant approved true
run_cmd mutate \`Pairing.Spec.recheck_spec \`fluxdown_link.pairing.pairing_grant \`grantAll \`Unrequested
example : ¬ Unrequested := by
  intro h
  have e := h true false false
  simp [grantAll, pairing.pairing_grant, manager.control_allowed] at e

def ignoreRevocation (granted _ : Bool) : RustM Bool := .ok granted
run_cmd mutate \`Pairing.Spec.recheck_spec \`fluxdown_link.manager.control_allowed \`ignoreRevocation \`Revoked
example : ¬ Revoked := by
  intro h
  have e := h true true true
  simp [ignoreRevocation, pairing.pairing_grant] at e
`;

export function mutations(mod: string) {
  if (mod === "Delivery") return prelude + delivery;
  if (mod === "Engine") return prelude + engine;
  if (mod === "Host") return prelude + host;
  if (mod === "Pairing") return prelude + pairing;
  throw Error(`${mod} 缺少变异用例`);
}
