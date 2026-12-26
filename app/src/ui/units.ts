// 数值与单位的换算（纯函数）。界面显示「数字 + 单位」，对外始终是基本单位的值。

export interface NumberUnit {
  key: string;
  /** 显示文字，如 `MB/s`。 */
  label: string;
  /** 1 个该单位等于多少基本单位。 */
  factor: number;
  /** 显示的小数位；默认 2，基本单位自己（`factor` 为 1）默认 0。 */
  decimals?: number;
}

const decimalsOf = (unit: NumberUnit): number => unit.decimals ?? (unit.factor === 1 ? 0 : 2);

/** 基本单位 -> 显示值；按小数位取整，避免 0.1 + 0.2 式的尾数。 */
export function toShown(base: number, unit: NumberUnit): number {
  const scale = 10 ** decimalsOf(unit);
  return Math.round((base / unit.factor) * scale) / scale;
}

/** 显示值 -> 基本单位：换算出的值取整；基本单位自己保留它声明的小数位（如分享率 1.5）。 */
export function toBase(shown: number, unit: NumberUnit): number {
  const scale = unit.factor === 1 ? 10 ** decimalsOf(unit) : 1;
  return Math.round(shown * unit.factor * scale) / scale;
}

/** 显示这个值最合适的单位：能无损显示且数字不小于 1 的最大单位；都不行时用最接近的。 */
export function bestUnit(units: readonly NumberUnit[], base: number | null): NumberUnit {
  const ordered = [...units].sort((a, b) => b.factor - a.factor);
  if (base === null || base === 0) return units[0];
  const large = ordered.filter((unit) => Math.abs(base) >= unit.factor);
  return large.find((unit) => toBase(toShown(base, unit), unit) === base) ?? large[0] ?? ordered[ordered.length - 1];
}
