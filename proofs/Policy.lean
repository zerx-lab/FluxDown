-- 决定的纯模型。输入为已经核实的事实，不推断宿主是否正确读取登录态或完成 IO。
namespace Policy

inductive Collection where
  | rss | webhook | pluginConfig | proxy | grant
  deriving DecidableEq

def credentials (kind : Collection) (localOptIn confirmed : Bool) : Bool :=
  match kind with
  | .rss | .webhook | .pluginConfig => localOptIn && confirmed
  | .proxy | .grant => false

theorem credential_scope (kind : Collection) (on consent : Bool) :
    credentials kind on consent = true ↔
    (kind = .rss ∨ kind = .webhook ∨ kind = .pluginConfig) ∧ on = true ∧ consent = true := by
  cases kind <;> simp [credentials]

structure Crowd where
  enabled : Bool
  pending : Nat

def crowdStep (s : Crowd) (enable direct https trusted : Bool) : Crowd :=
  if !enable then ⟨false, 0⟩ else
  ⟨true, if direct && https && trusted then min (s.pending + 1) 256 else s.pending⟩

theorem opt_out (s : Crowd) (d h t : Bool) :
    crowdStep s false d h t = ⟨false, 0⟩ := by simp [crowdStep]

theorem sample_requires_trust (s : Crowd) (on d h t : Bool)
    (grew : s.pending < (crowdStep s on d h t).pending) :
    on = true ∧ d = true ∧ h = true ∧ t = true := by
  cases on <;> cases d <;> cases h <;> cases t <;> simp_all [crowdStep]

def mayUpload (enabled loggedIn : Bool) (pending : Nat) := enabled && loggedIn && pending != 0

theorem upload_gate (on login : Bool) (n : Nat) :
    mayUpload on login n = true ↔ on = true ∧ login = true ∧ n ≠ 0 := by
  simp [mayUpload, and_assoc]

def silentInstall (optIn windows downloading seeding elevation android : Bool) : Bool :=
  optIn && !(windows || downloading || seeding || elevation || android)

theorem silent_gate (on w d s e a : Bool) :
    silentInstall on w d s e a = true ↔
    on = true ∧ w = false ∧ d = false ∧ s = false ∧ e = false ∧ a = false := by
  simp [silentInstall, and_assoc]

def downloadAccess (unlimited admitted asset network quota : Bool) :=
  (admitted && asset && network && (unlimited || quota), !unlimited)

theorem quota_only (admitted asset network quota : Bool) :
    downloadAccess true admitted asset network quota = (admitted && asset && network, false) := by
  simp [downloadAccess]

end Policy
