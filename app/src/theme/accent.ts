// 强调色：方案 / 自定义色的线上编码，浅深两套令牌的派生，运行时应用。
// 线上规则与两端旧应用一致：PC 只认 blue / green / violet / rose / custom;orange、indigo 写成
// `custom` + 对应 ARGB，读回时按色值认回预设，同步到 PC 仍是同一种颜色。
import { setTheme, type Theme } from "nsh";
import manifest from "../../nsh.json";
import { contrast, mix, type Oklch, parseHex, type Rgb, toHex, toOklch, withLightness } from "./color";

export type AccentPreset = "blue" | "green" | "violet" | "rose" | "orange" | "indigo";
export type AccentScheme = AccentPreset | "custom";

export interface Accent {
  scheme: AccentScheme;
  /** 用户看到并选中的颜色，`0xRRGGBB`；界面用的令牌由它派生。 */
  rgb: Rgb;
}

/** 设置页的展示顺序。 */
export const ACCENT_PRESETS: readonly { scheme: AccentPreset; rgb: Rgb }[] = [
  { scheme: "blue", rgb: 0x3b82f6 },
  { scheme: "green", rgb: 0x34c759 },
  { scheme: "violet", rgb: 0xaf52de },
  { scheme: "rose", rgb: 0xff2d55 },
  { scheme: "orange", rgb: 0xff9500 },
  { scheme: "indigo", rgb: 0x6366f1 },
];

export const ACCENT_SCHEME_KEY = "appearance.color_scheme";
export const ACCENT_CUSTOM_KEY = "appearance.custom_color";

/** PC 端认识的预设。 */
const SHARED: readonly string[] = ["blue", "green", "violet", "rose"];

export function presetAccent(scheme: AccentPreset): Accent {
  return ACCENT_PRESETS.find((preset) => preset.scheme === scheme) as Accent;
}

/** 自定义色；恰好等于某个预设时就是那个预设。 */
export function customAccent(rgb: Rgb): Accent {
  const value = rgb & 0xffffff;
  return ACCENT_PRESETS.find((preset) => preset.rgb === value) ?? { scheme: "custom", rgb: value };
}

/** 主机偏好 -> 强调色；缺失、未知方案或 `custom` 没有带颜色时为 null（保持本机当前值）。 */
export function decodeAccent(scheme: unknown, customColor: unknown): Accent | null {
  if (typeof scheme !== "string") return null;
  if (SHARED.includes(scheme)) return presetAccent(scheme as AccentPreset);
  if (scheme !== "custom" || typeof customColor !== "number" || !Number.isInteger(customColor)) return null;
  // 线上是无符号 32 位 ARGB，超出有符号范围；只取低 24 位。
  return customAccent(customColor % 0x1000000);
}

/** 强调色 -> 要一起写入的主机偏好。 */
export function encodeAccent(accent: Accent): Record<string, string | number> {
  if (SHARED.includes(accent.scheme)) return { [ACCENT_SCHEME_KEY]: accent.scheme };
  return { [ACCENT_SCHEME_KEY]: "custom", [ACCENT_CUSTOM_KEY]: 0xff000000 + accent.rgb };
}

export interface AccentTokens {
  primary: string;
  "primary-foreground": string;
  "primary-soft": string;
}

type Appearance = "light" | "dark";

const base = manifest.theme.cssVars;
const surface = (appearance: Appearance, name: "background" | "card" | "raised") => parseHex(base[appearance][name]);

/** 正文级对比度。 */
const TEXT_CONTRAST = 4.5;

/** 从选中的颜色出发改变明度，直到在全部底色上都够清楚；方向由外观决定，色相与彩度尽量保留。 */
function readable(seed: Oklch, surfaces: readonly Rgb[], appearance: Appearance): Rgb {
  const step = appearance === "light" ? -0.005 : 0.005;
  for (let l = seed.l; l > 0 && l < 1; l += step) {
    const candidate = withLightness(seed, l);
    if (surfaces.every((color) => contrast(candidate, color) >= TEXT_CONTRAST)) return candidate;
  }
  return appearance === "light" ? 0x000000 : 0xffffff;
}

function derive(accent: Accent, appearance: Appearance): AccentTokens {
  // 默认蓝就是设计稿的令牌，不经算法。
  if (accent.scheme === "blue") {
    const tokens = base[appearance];
    return {
      primary: tokens.primary,
      "primary-foreground": tokens["primary-foreground"],
      "primary-soft": tokens["primary-soft"],
    };
  }
  const card = surface(appearance, "card");
  const soft = mix(accent.rgb, card, appearance === "light" ? 0.1 : 0.16);
  const surfaces = [surface(appearance, "background"), card, surface(appearance, "raised"), soft];
  const primary = readable(toOklch(accent.rgb), surfaces, appearance);
  const inks = [parseHex(base.light["primary-foreground"]), parseHex(base.dark["primary-foreground"])];
  const ink = contrast(inks[0], primary) >= contrast(inks[1], primary) ? inks[0] : inks[1];
  return { primary: toHex(primary), "primary-foreground": toHex(ink), "primary-soft": toHex(soft) };
}

export function deriveAccent(accent: Accent): Record<Appearance, AccentTokens> {
  return { light: derive(accent, "light"), dark: derive(accent, "dark") };
}

/** 换强调色：其余令牌仍是 `nsh.json` 的值。 */
export function applyAccent(accent: Accent): void {
  if (accent.scheme === "blue") {
    setTheme(null);
    return;
  }
  const tokens = deriveAccent(accent);
  const theme: Theme = {
    cssVars: { theme: base.theme, light: { ...base.light, ...tokens.light }, dark: { ...base.dark, ...tokens.dark } },
  };
  setTheme(theme);
}
