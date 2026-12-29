// 宿主主题快照 → 响应式外观值。键与 `website-v2/src/lib/gpui-theme/registry.json` 一致；
// 缺键时按明暗两套默认值（FluxDown 默认主题）补齐。
import { setColorScheme, setTheme, signal } from "nsh";
import type { ThemeSnapshot } from "../protocol";

const LIGHT = {
  background: "#f8f9faff",
  foreground: "#09090bff",
  surface: "#ffffffff",
  surfaceForeground: "#09090bff",
  primary: "#3b82f6ff",
  primaryForeground: "#ffffffff",
  secondary: "#f1f3f5ff",
  secondaryForeground: "#09090bff",
  muted: "#f1f3f5ff",
  mutedForeground: "#71717aff",
  accent: "#3b82f61f",
  accentForeground: "#3b82f6ff",
  destructive: "#ef4444ff",
  destructiveForeground: "#ffffffff",
  border: "#e4e4e7ff",
  input: "#e4e4e7ff",
  ring: "#3b82f6ff",
  success: "#1f9d55ff",
  warning: "#c77c02ff",
};

const DARK: typeof LIGHT = {
  background: "#1c1c1eff",
  foreground: "#f5f5f7ff",
  surface: "#2c2c2eff",
  surfaceForeground: "#f5f5f7ff",
  primary: "#3b82f6ff",
  primaryForeground: "#ffffffff",
  secondary: "#3a3a3cff",
  secondaryForeground: "#f5f5f7ff",
  muted: "#3a3a3cff",
  mutedForeground: "#a1a1a6ff",
  accent: "#3b82f633",
  accentForeground: "#3b82f6ff",
  destructive: "#ef4444ff",
  destructiveForeground: "#ffffffff",
  border: "#48484aff",
  input: "#48484aff",
  ring: "#3b82f6ff",
  success: "#30d158ff",
  warning: "#ffb340ff",
};

export type ColorName =
  | keyof typeof LIGHT
  | "info"
  | "hairline"
  | "rowHover"
  | "accentText"
  | "progressTrack"
  | "progressFill";

export interface TextStyleToken {
  fontSize: number;
  lineHeight: number;
}

export interface Look {
  dark: boolean;
  color: Record<ColorName, string>;
  radius: { sm: number; md: number; lg: number };
  space: { none: number; xxs: number; xs: number; sm: number; md: number; lg: number; xl: number; xxl: number };
  text: Record<"caption" | "xs" | "sm" | "md" | "lg" | "xl", TextStyleToken>;
  mono: string;
  /** 按钮 / 输入框统一高度（`density.control`）。 */
  control: number;
  /** 复选框边长（`density.checkMark`）。 */
  check: number;
}

/** `#rrggbb(aa)` 的透明度乘以 `alpha`。 */
export function withAlpha(color: string, alpha: number): string {
  const base = color.length >= 9 ? parseInt(color.slice(7, 9), 16) : 255;
  return color.slice(0, 7) + Math.round(base * alpha).toString(16).padStart(2, "0");
}

export function resolveLook(snapshot: ThemeSnapshot | undefined): Look {
  const dark = snapshot?.dark ?? false;
  const tokens = snapshot?.tokens ?? {};
  const defaults = dark ? DARK : LIGHT;
  const color = (name: string, fallback: string) => {
    const raw = tokens[`colors.${name}`];
    return typeof raw === "string" && raw ? raw : fallback;
  };
  const length = (path: string, fallback: number) => {
    const raw = tokens[path];
    if (typeof raw === "number") return raw;
    if (typeof raw !== "string") return fallback;
    const value = parseFloat(raw);
    return Number.isFinite(value) ? (raw.endsWith("rem") ? value * 16 : value) : fallback;
  };
  const base = {} as Record<ColorName, string>;
  for (const name of Object.keys(defaults) as (keyof typeof LIGHT)[]) base[name] = color(name, defaults[name]);
  base.info = color("info", base.primary);
  base.hairline = color("hairline", base.border);
  base.rowHover = color("rowHover", withAlpha(base.foreground, 0.05));
  base.accentText = color("accentText", base.primary);
  base.progressTrack = color("progressTrack", withAlpha(base.mutedForeground, 0.22));
  base.progressFill = color("progressFill", base.primary);
  const text = (name: string, size: number, line: number): TextStyleToken => ({
    fontSize: length(`typography.${name}.size`, size),
    lineHeight: length(`typography.${name}.lineHeight`, line),
  });
  const mono = tokens["typography.mono"];
  return {
    dark,
    color: base,
    radius: { sm: length("radius.sm", 3), md: length("radius.md", 6), lg: length("radius.lg", 8) },
    space: {
      none: 0,
      xxs: length("spacing.xxs", 2),
      xs: length("spacing.xs", 4),
      sm: length("spacing.sm", 8),
      md: length("spacing.md", 12),
      lg: length("spacing.lg", 16),
      xl: length("spacing.xl", 24),
      xxl: length("spacing.xxl", 32),
    },
    text: {
      caption: text("caption", 11, 14),
      xs: text("xs", 12, 16),
      sm: text("sm", 13, 18),
      md: text("md", 16, 24),
      lg: text("lg", 18, 28),
      xl: text("xl", 20, 28),
    },
    // 宿主可能给 GPUI 的占位字体名（以 `.` 开头），那种交给系统等宽字体。
    mono: typeof mono === "string" && mono && !mono.startsWith(".") && !mono.startsWith("__") ? mono : "monospace",
    control: length("density.control", 28),
    check: length("density.checkMark", 16),
  };
}

const look = signal(resolveLook(undefined));

/** 当前外观；在绑定里读取即可随主题变化原地更新。 */
export const theme = () => look();

/**
 * 应用宿主主题。控件直接读 `theme()`；同时把语义色交给 NSH 主题，
 * 让原生部件（光标、选区、Markdown、下拉浮层）跟随。
 */
export function applyTheme(snapshot: ThemeSnapshot | undefined): void {
  const next = resolveLook(snapshot);
  const c = next.color;
  const vars: Record<string, string> = {
    background: c.background,
    foreground: c.foreground,
    card: c.surface,
    "card-foreground": c.surfaceForeground,
    popover: c.surface,
    "popover-foreground": c.surfaceForeground,
    primary: c.primary,
    "primary-foreground": c.primaryForeground,
    secondary: c.secondary,
    "secondary-foreground": c.secondaryForeground,
    muted: c.muted,
    "muted-foreground": c.mutedForeground,
    accent: c.muted,
    "accent-foreground": c.foreground,
    destructive: c.destructive,
    "destructive-foreground": c.destructiveForeground,
    border: c.border,
    input: c.input,
    ring: c.ring,
    radius: `${next.radius.md}px`,
  };
  look.set(next);
  setColorScheme(next.dark ? "dark" : "light");
  setTheme({ cssVars: { light: vars, dark: vars } });
}
