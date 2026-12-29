// 颜色计算（纯函数）：sRGB 整数 `0xRRGGBB` 与 OKLCH 互转、对比度、混色。

export type Rgb = number;

const channel = (rgb: Rgb, shift: number) => ((rgb >> shift) & 0xff) / 255;
const toLinear = (c: number) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
const toGamma = (c: number) => (c <= 0.0031308 ? c * 12.92 : 1.055 * c ** (1 / 2.4) - 0.055);

/** WCAG 相对亮度。 */
export function luminance(rgb: Rgb): number {
  return 0.2126 * toLinear(channel(rgb, 16)) + 0.7152 * toLinear(channel(rgb, 8)) + 0.0722 * toLinear(channel(rgb, 0));
}

/** WCAG 对比度，1 到 21。 */
export function contrast(a: Rgb, b: Rgb): number {
  const x = luminance(a);
  const y = luminance(b);
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}

/** `amount` 份 `top` 盖在 `base` 上（sRGB 混合，与 CSS `color-mix(in srgb, …)` 相同）。 */
export function mix(top: Rgb, base: Rgb, amount: number): Rgb {
  const at = (shift: number) => Math.round(((top >> shift) & 0xff) * amount + ((base >> shift) & 0xff) * (1 - amount));
  return (at(16) << 16) | (at(8) << 8) | at(0);
}

export function toHex(rgb: Rgb): string {
  return `#${(rgb & 0xffffff).toString(16).padStart(6, "0").toUpperCase()}`;
}

export function parseHex(hex: string): Rgb {
  if (!/^#[0-9a-f]{6}$/i.test(hex)) throw new TypeError(`不是 #RRGGBB 颜色:${hex}`);
  return Number.parseInt(hex.slice(1), 16);
}

export interface Oklch {
  l: number;
  c: number;
  /** 弧度。 */
  h: number;
}

export function toOklch(rgb: Rgb): Oklch {
  const r = toLinear(channel(rgb, 16));
  const g = toLinear(channel(rgb, 8));
  const b = toLinear(channel(rgb, 0));
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  const a = 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s;
  const k = 0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s;
  return { l: 0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s, c: Math.hypot(a, k), h: Math.atan2(k, a) };
}

function linearOf(color: Oklch): [number, number, number] {
  const a = color.c * Math.cos(color.h);
  const k = color.c * Math.sin(color.h);
  const l = (color.l + 0.3963377774 * a + 0.2158037573 * k) ** 3;
  const m = (color.l - 0.1055613458 * a - 0.0638541728 * k) ** 3;
  const s = (color.l - 0.0894841775 * a - 1.291485548 * k) ** 3;
  return [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ];
}

/** 换成指定明度，色相不变；超出 sRGB 时只降彩度，不裁通道（裁通道会偏色）。 */
export function withLightness(color: Oklch, l: number): Rgb {
  const fits = (c: number) => linearOf({ l, c, h: color.h }).every((v) => v >= -0.0005 && v <= 1.0005);
  let c = color.c;
  if (!fits(c)) {
    let low = 0;
    let high = c;
    for (let i = 0; i < 20; i++) {
      const mid = (low + high) / 2;
      if (fits(mid)) low = mid;
      else high = mid;
    }
    c = low;
  }
  const [r, g, b] = linearOf({ l, c, h: color.h }).map((v) => Math.round(toGamma(Math.min(1, Math.max(0, v))) * 255));
  return (r << 16) | (g << 8) | b;
}
