import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine.ts_remux.timing

namespace Engine.Spec

-- first、last 是展示时间戳的两端；tail 是末帧名义时长，三者使用同一时基。
def presentation_span_spec : Prop := ∀ (first last : U64) (tail : U32),
  let span := last.val - first.val + tail.val
  if first.val ≤ last.val ∧ span < 2^64 then
    ∃ n, presentation_span first last tail = .ok (.Some n) ∧ n.val = span
  else presentation_span first last tail = .ok .None

end Engine.Spec
