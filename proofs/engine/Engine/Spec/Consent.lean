import Engine.Extraction

namespace Engine.Spec

-- BT 防吸血：本机排队须显式同意，排除私种与云名单回流。登录校验属于上传端。
def evidence_spec : Prop := ∀ enabled privateTorrent cloud : Bool,
  fluxdown_engine.bt_guard.events.evidence_allowed enabled privateTorrent cloud =
    Aeneas.Std.RustM.ok (decide (enabled = true ∧ privateTorrent = false ∧ cloud = false))

end Engine.Spec
