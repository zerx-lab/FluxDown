// 滑杆与步进器的取值规则（纯函数）。从下限起按步长取值，上限总能取到；滑杆的位置从 0 到 1。

export interface Range {
  min: number;
  /** 没有上限时为 `Infinity`。 */
  max: number;
  step: number;
}

export interface SliderRange extends Range {
  /** `logarithmic` 的下限必须大于 0。 */
  scale: "linear" | "logarithmic";
}

export const stepBy = ({ min, max, step }: Range, value: number, direction: 1 | -1): number =>
  Math.min(max, Math.max(min, value + direction * step));

export function positionOf({ min, max, scale }: SliderRange, value: number): number {
  if (max <= min) return 0;
  const position = scale === "logarithmic" ? Math.log(value / min) / Math.log(max / min) : (value - min) / (max - min);
  return Math.min(1, Math.max(0, position));
}

export function valueAt(range: SliderRange, position: number): number {
  const { min, max, scale } = range;
  if (max <= min) return min;
  return snap(range, scale === "logarithmic" ? min * (max / min) ** position : min + (max - min) * position);
}

/** 读屏调一次走十分之一，至少一格。 */
export function pageBy(range: SliderRange, value: number, direction: 1 | -1): number {
  const next = valueAt(range, Math.min(1, Math.max(0, positionOf(range, value) + direction / 10)));
  return next === value ? stepBy(range, value, direction) : next;
}

function snap({ min, max, step }: Range, value: number): number {
  const low = min + Math.floor((value - min) / step) * step;
  const high = Math.min(low + step, max);
  const nearest = value - low < high - value ? low : high;
  // 去掉 0.1 + 0.2 这类误差：小数位不多于步长与上下限。
  return Number(nearest.toFixed(Math.max(decimals(min), decimals(max), decimals(step))));
}

const decimals = (value: number): number => String(value).split(".")[1]?.length ?? 0;
