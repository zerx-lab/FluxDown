import Host.Extraction
import Policy

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_agent sync.scope update.automatic

namespace Host.Spec

-- 本机开关由端上确认后提交。未列出的集合即使读到旧的 true 也不能上传凭据。
def credential_spec : Prop := ∀ (kind : CredentialScope) (opted : Bool),
  credential_allowed kind opted = .ok (match kind with
    | .Rss | .Webhook | .PluginSettings => opted
    | .Other => false)

-- 返回第二位是清除已同步凭据的请求。重复关闭不会反复发起清除。
def credential_step_spec : Prop := ∀ (kind : CredentialScope) (old requested : Bool),
  let share := match kind with
    | .Rss | .Webhook | .PluginSettings => requested
    | .Other => false
  credential_step kind old requested = .ok (share, old && !share) ∧
  credential_step kind share false = .ok (false, share) ∧
  credential_step kind false false = .ok (false, false)

-- 两种上传各自读取设备设置，登录事实由 CloudApi 提供。
def upload_spec : Prop := ∀ on login : Bool,
  cloud.upload_allowed on login = .ok (decide (on = true ∧ login = true))

-- 官方云端检查在读凭据之前。旧凭据允许空 issuer；插件来源不能继承令牌。
def member_spec : Prop := ∀ legacy official unlimited plugin custom : Bool,
  (do
    let eligible ← cloud.client.member_eligible legacy official unlimited
    let attach ← update.attach_member_token plugin custom
    RustM.ok (eligible && attach)) =
  .ok (decide ((legacy = true ∨ official = true) ∧ unlimited = true ∧ plugin = false ∧ custom = false))

def idle_step_spec : Prop := ∀ idle eligible : Bool,
  idle_step idle eligible = .ok (if eligible then (idle, !idle) else (false, false))

-- 未知状态不得误判为空闲；暂停、已完成、失败也要排除两种做种状态。
def task_idle_spec : Prop := ∀ status seeding : I32,
  task_idle status seeding = .ok (decide ((status.val = 2 ∨ status.val = 3 ∨ status.val = 4) ∧
    seeding.val ≠ 1 ∧ seeding.val ≠ 8))

def candidate_spec : Prop := ∀ ready manual desktop declined windows : Bool,
  silent_candidate ready manual desktop declined windows = .ok
    (decide (ready = true ∧ manual = false ∧ desktop = true ∧ declined = false ∧ windows = false))

def preferences_spec : Prop := ∀ optIn autoCheck sameChannel skipped : Bool,
  silent_preferences optIn autoCheck sameChannel skipped = .ok
    (decide (optIn = true ∧ autoCheck = true ∧ sameChannel = true ∧ skipped = false))

-- UI 的确认结果折叠进设备本地开关。证明包含默认拒绝的代理和插件授权两类。
def consent_policy_spec : Prop := ∀ (kind : Policy.Collection) (opted confirmed : Bool),
  let scope : CredentialScope := match kind with
    | .rss => .Rss
    | .webhook => .Webhook
    | .pluginConfig => .PluginSettings
    | .proxy | .grant => .Other
  credential_allowed scope (opted && confirmed) = .ok (Policy.credentials kind opted confirmed)

-- 批处理器只对非空批次发起请求。每个批次都要重验开关与登录状态。
def upload_policy_spec : Prop := ∀ (on login : Bool) (pending : Nat),
  (do
    let allowed ← cloud.upload_allowed on login
    RustM.ok (allowed && pending != 0)) = .ok (Policy.mayUpload on login pending)

-- 手动安装原因涵盖需要提权的情形，非桌面安装包统一排除。
-- 以任意一个任务为见证，完整快照还要求所有任务均空闲、无待处理请求。
def silent_policy_spec : Prop := ∀ (ready manual desktop declined windows opted autoCheck
    sameChannel skipped : Bool) (status seeding : I32),
  (do
    let candidate ← silent_candidate ready manual desktop declined windows
    let prefs ← silent_preferences opted autoCheck sameChannel skipped
    let idle ← task_idle status seeding
    RustM.ok (candidate && prefs && idle)) =
  .ok (ready && !declined && autoCheck && sameChannel && !skipped &&
    Policy.silentInstall opted windows
      (decide (status.val ≠ 2 ∧ status.val ≠ 3 ∧ status.val ≠ 4))
      (decide (seeding.val = 1 ∨ seeding.val = 8)) manual (!desktop))

def consecutive_idle_spec : Prop := ∀ first second : Bool,
  (do
    let (early, armed) ← idle_step false first
    let (install, _) ← idle_step armed second
    RustM.ok (early, install)) = .ok (false, first && second)

end Host.Spec
