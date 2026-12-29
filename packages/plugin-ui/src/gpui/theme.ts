// 宿主主题快照 → `cx.theme()`（gpui-base 语义令牌）。
import { computed, host, signal } from "nsh";
import type { PluginParams, ThemeSnapshot } from "../protocol";

export const COLOR_NAMES = [
  "background", "foreground", "surface", "surface_foreground", "primary", "primary_foreground", "secondary",
  "secondary_foreground", "muted", "muted_foreground", "accent", "accent_foreground", "destructive",
  "destructive_foreground", "border", "input", "ring", "selection",
] as const;
export type ColorName = (typeof COLOR_NAMES)[number];

// 宿主没有给出的令牌按 gpui-component 默认主题兜底（`theme/default-theme.json`），顺序同 `COLOR_NAMES`。
const LIGHT = ["#ffffff", "#0a0a0a", "#ffffff", "#0a0a0a", "#171717", "#fafafa", "#e5e5e5", "#171717", "#f5f5f5", "#737373", "#f5f5f5", "#171717", "#ef4444", "#fafafa", "#e5e5e5", "#e5e5e5", "#a3a3a3", "#55a0fc4d"];
const DARK = ["#0a0a0a", "#fafafa", "#0a0a0a", "#fafafa", "#fafafa", "#171717", "#262626", "#fafafa", "#262626", "#a3a3a3", "#262626", "#fafafa", "#f87171", "#dc2626", "#262626", "#2f2f2f", "#737373", "#1d4ed84d"];
/** `src/ui` 另用的语义色，同样取默认主题。 */
const STATUS = {
  light: { success: "#22c55e", warning: "#eab308", info: "#06b6d4" },
  dark: { success: "#4ade80", warning: "#facc15", info: "#22d3ee" },
};

const SPACING = { xxs: 2, xs: 4, sm: 8, md: 12, lg: 16, xl: 24, xxl: 32 };
const RADIUS = { none: 0, sm: 3, md: 6, lg: 8, xl: 12, full: 9999 };
// `gpui-base` 的 `TypographyTokens` 默认值。
const TEXT = { xs: [12, 16, 400], sm: [14, 20, 400], md: [16, 24, 400], lg: [18, 28, 400], xl: [20, 28, 400], mono_md: [13, 20, 400] } as const;

export const params = host.params as unknown as Partial<PluginParams>;

const snapshot = signal<ThemeSnapshot>(params.theme ?? { revision: 0, dark: false, tokens: {} });
host.on("fluxdown.theme", (next: unknown) => snapshot.set(next as ThemeSnapshot));

interface ThemeOverride {
  appearance: "light" | "dark";
  tokens: Record<string, Record<string, unknown>>;
}
const override = signal<ThemeOverride | null>(null);

export const hostTheme = (): ThemeSnapshot => snapshot();

export interface Theme {
  readonly appearance: "light" | "dark";
  readonly is_dark: boolean;
  readonly colors: Readonly<Record<ColorName, string>>;
  readonly spacing: Readonly<typeof SPACING>;
  readonly radius: Readonly<typeof RADIUS>;
  readonly typography: Readonly<Record<string, unknown>>;
  readonly [color: string]: unknown;
}

const camel = (name: string) => name.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase());

const resolved = computed((): Theme => {
  const { tokens, dark } = snapshot();
  const custom = override();
  const isDark = custom ? custom.appearance === "dark" : dark;
  const string = (key: string) => (typeof tokens[key] === "string" ? (tokens[key] as string) : undefined);
  const number = (key: string, fallback: number) => (typeof tokens[key] === "number" ? (tokens[key] as number) : fallback);
  const colors = Object.fromEntries(
    COLOR_NAMES.map((name, i) => [name, (custom?.tokens.colors?.[name] as string | undefined) ?? string(`colors.${camel(name)}`) ?? (isDark ? DARK : LIGHT)[i]!]),
  ) as Record<ColorName, string>;
  const scale = <T extends Record<string, number>>(prefix: string, base: T): T =>
    Object.fromEntries(Object.entries(base).map(([k, v]) => [k, (custom?.tokens[prefix]?.[k] as number | undefined) ?? number(`${prefix}.${k}`, v)])) as T;
  const typography: Record<string, unknown> = {
    sans: (custom?.tokens.typography?.sans as string | undefined) ?? string("typography.sans") ?? "system-ui",
    mono: (custom?.tokens.typography?.mono as string | undefined) ?? string("typography.mono") ?? "monospace",
  };
  for (const [step, [size, line, weight]] of Object.entries(TEXT)) {
    const key = camel(step);
    typography[step] = Object.freeze({
      size: number(`typography.${key}.size`, size),
      line_height: number(`typography.${key}.lineHeight`, line),
      weight: number(`typography.${key}.weight`, weight),
      ...(custom?.tokens.typography?.[step] as object | undefined),
    });
  }
  return Object.freeze({
    ...colors,
    appearance: isDark ? "dark" : "light",
    is_dark: isDark,
    colors: Object.freeze(colors),
    spacing: Object.freeze(scale("spacing", SPACING)),
    radius: Object.freeze(scale("radius", RADIUS)),
    typography: Object.freeze(typography),
  });
});

export const theme = (): Theme => resolved();

/** 使用宿主主题（脚本没有 `set_theme`）。桌面端此时按 `crates/theme` 的 `project_onto_kit` 覆盖组件配色，下面两处与它一致。 */
export const hosted = computed(() => override() === null && snapshot().tokens["colors.surface"] !== undefined);

/** 组件自身取用的颜色。脚本的 `cx.theme()` 走 `theme()`，不受投影影响。 */
export const colors = computed((): Theme["colors"] => {
  const c = resolved().colors;
  return hosted() ? { ...c, background: c.surface } : c;
});

/** gpui-component 另有、但不在 `cx.theme()` 里的颜色；没有宿主主题时取默认主题。 */
export const kitColors = computed(() => {
  const { colors: c, is_dark } = resolved();
  if (hosted() || override() !== null) return { sidebar: c.surface, sidebarAccent: c.accent, segmented: c.muted };
  return is_dark
    ? { sidebar: "#0a0a0a", sidebarAccent: "#262626", segmented: "#171717" }
    : { sidebar: "#fafafa", sidebarAccent: "#e5e5e5", segmented: "#f5f5f5" };
});

/** 窗口正文字号兼 rem。桌面端把 `typography.sm.size` 投影成组件主题字号（`crates/theme` 的 `project_onto_kit`）。 */
export const bodySize = computed((): number => {
  const size = snapshot().tokens["typography.sm.size"] as unknown;
  return typeof size === "number" && size > 0 ? size : 16;
});

/** 交给 `src/ui` 与原生控件的快照：颜色与 `colors()` 一致。 */
export function uiSnapshot(): ThemeSnapshot {
  const { revision, tokens } = snapshot();
  const current = resolved();
  const merged: ThemeSnapshot["tokens"] = { ...tokens };
  for (const [name, color] of Object.entries(STATUS[current.appearance])) merged[`colors.${name}`] ??= color;
  for (const name of COLOR_NAMES) merged[`colors.${camel(name)}`] = colors()[name];
  return { revision, dark: current.is_dark, tokens: merged };
}

/** `gpui-base` 的 `set_theme`。 */
export function setTheme(next: ThemeOverride): void {
  if (typeof next !== "object" || next === null || (next.appearance !== "light" && next.appearance !== "dark") || typeof next.tokens !== "object")
    throw new TypeError('set_theme(theme) expects { appearance: "light" | "dark", tokens }');
  override.set(next);
}
