import Engine.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxdown_engine.dash_downloader.live.timeline

namespace Engine.Spec

def dash_timeline_spec : Prop := ∀ (scale : U64) (entries : Usize),
  valid_timeline scale entries = .ok (decide (0 < scale.val ∧ 0 < entries.val ∧ entries.val ≤ 10000))

def dash_interval_spec : Prop := ∀ (start previous duration : U64) (partialUnit : Bool),
  valid_interval start previous duration partialUnit =
    .ok (decide (previous.val ≤ start.val ∧ 0 < duration.val ∧ partialUnit = false))

-- The first integral nanosecond at or after the media instant, on either side of the offset.
def dash_presentation_spec : Prop := ∀ (tick offset scale : U64), 0 < scale.val →
  ∃ n, presentation tick offset scale = .ok n ∧
    let ns := ((tick.val : Int) - offset.val) * 1000000000
    (n.val - 1) * scale.val < ns ∧ ns ≤ n.val * scale.val

-- A complete segment is eligible on [availability, availability + depth).
def dash_availability_spec : Prop := ∀ (atTime now : I128) (depth : core.option.Option I128),
  (∀ d, depth = .Some d → 0 ≤ d.val ∧ atTime.val + d.val < 2^127) →
  availability atTime now depth = .ok
    (if now.val < atTime.val then .Future else match depth with
     | .None => .Ready
     | .Some d => if now.val < atTime.val + d.val then .Ready else .Expired)

def dashCeiling (n d : Nat) : Nat := n / d + if n % d = 0 then 0 else 1

def dash_period_spec : Prop := ∀ (ns : U128) (scale offset : U64),
  let product := ns.val * scale.val
  let endpoint := offset.val + dashCeiling product 1000000000
  if product < 2^128 ∧ endpoint < 2^64 then
    ∃ t, period_end ns scale offset = .ok (.Some t) ∧ t.val = endpoint
  else period_end ns scale offset = .ok .None

-- Only an explicit following S forbids a partial last interval. Every accepted count is positive.
def dash_repeat_spec : Prop := ∀ (r : I64) (start duration : U64)
    (boundary : core.option.Option U64) (successor : Bool), 0 < duration.val →
  let result := repeat_count r start duration boundary successor
  if 0 ≤ r.val then ∃ n, result = .ok (.Ok n) ∧ n.val = r.val.toNat + 1 ∧ 0 < n.val
  else if r.val ≠ -1 then result = .ok (.Err .Invalid)
  else match boundary with
    | .None => result = .ok (.Err .Unbounded)
    | .Some stop =>
      let span := stop.val - start.val
      if stop.val ≤ start.val then result = .ok (.Err .Empty)
      else if successor = true ∧ span % duration.val ≠ 0 then result = .ok (.Err .Overlap)
      else ∃ n, result = .ok (.Ok n) ∧ n.val = dashCeiling span duration.val ∧ 0 < n.val

def dash_bounds_spec : Prop := ∀ total start duration count : U64,
  let size := total.val + count.val
  let stop := start.val + count.val * duration.val
  if size ≤ 10000 ∧ stop < 2^64 then
    ∃ n t, run_bounds total start duration count = .ok (.Some (n, t)) ∧ n.val = size ∧ t.val = stop
  else run_bounds total start duration count = .ok .None

-- The final segment may be numbered u64::MAX only if no successor is required.
def dash_number_spec : Prop := ∀ (first count : U64) (successor : Bool), 0 < count.val →
  let target := first.val + count.val - if successor then 0 else 1
  if target < 2^64 then ∃ n, run_number first count successor = .ok (.Some n) ∧ n.val = target
  else run_number first count successor = .ok .None

end Engine.Spec
