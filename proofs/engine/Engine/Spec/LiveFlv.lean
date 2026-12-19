import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine.flv_downloader.parser

namespace Engine.Spec

-- DataOffset 从文件开头计数，不含首个零回指；Tag 上限则包含两端的封装。
def flv_header_spec : Prop := ∀ offset : Usize,
  if 9 ≤ offset.val ∧ offset.val ≤ 65536 then
    ∃ n, header_bytes offset = .ok (.Some n) ∧ n.val = offset.val + 4
  else header_bytes offset = .ok .None

def flv_tag_spec : Prop := ∀ payload : Usize,
  if payload.val + 11 + 4 ≤ 16777216 then
    ∃ n, tag_bytes payload = .ok (.Some n) ∧ n.val = payload.val + 11 + 4
  else tag_bytes payload = .ok .None

-- bytes 不含 AACPacketType；配置包本身不是样本，未配置时禁止接收原始帧。
def flv_aac_spec : Prop := ∀ (configured : Bool) (packet : U8) (bytes : Usize),
  aac_sample configured packet bytes = .ok
    (if packet.val = 1 ∧ configured = true ∧ 0 < bytes.val then .Some true
     else if packet.val = 0 ∧ 2 ≤ bytes.val then .Some false
     else .None)

-- 已完成边界及禁止位检查的 NAL，计数包含 NAL 头；只有带负载的图像切片算样本。
def flv_avc_spec : Prop := ∀ (kind : U8) (bytes : Usize),
  avc_sample kind bytes = .ok (decide (1 ≤ kind.val ∧ kind.val ≤ 5 ∧ 2 ≤ bytes.val))

end Engine.Spec
