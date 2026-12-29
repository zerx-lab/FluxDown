// 应用的语义令牌 → 插件界面的 `ThemeSnapshot`：键同 `website-v2/src/lib/gpui-theme/registry.json`，
// 值与 Web 同形（颜色 `#rrggbbaa`，长度为 px 数值）。
import { colorScheme, token, type Tokens } from "nsh";
import manifest from "../../../../nsh.json";
import type { ThemeSnapshot } from "../../../shared/pluginView";
import { touchSize } from "../../../theme";

type ColorToken = keyof Tokens;

const COLORS: Record<string, ColorToken> = {
  background: "background",
  foreground: "foreground",
  surface: "card",
  surfaceForeground: "card-foreground",
  primary: "primary",
  primaryForeground: "primary-foreground",
  secondary: "secondary",
  secondaryForeground: "secondary-foreground",
  muted: "muted",
  mutedForeground: "muted-foreground",
  accent: "accent",
  accentForeground: "accent-foreground",
  destructive: "destructive",
  destructiveForeground: "destructive-foreground",
  border: "border",
  input: "input",
  ring: "ring",
  success: "success",
  warning: "warning",
  info: "primary",
  textTertiary: "muted-foreground",
  hairline: "border",
  rowHover: "muted",
  chrome: "background",
  navHover: "muted",
  navSelected: "primary-soft",
  navSelectedForeground: "foreground",
  navSelectedIcon: "primary",
  accentText: "primary",
  caret: "primary",
  textSelection: "primary-soft",
  dragBorder: "primary",
  dropTarget: "primary-soft",
  statusDownloading: "primary",
  statusCompleted: "success",
  statusFailed: "destructive",
  statusPaused: "muted-foreground",
  statusQueued: "muted-foreground",
  progressTrack: "muted",
  progressFill: "primary",
};

const { container, control, inset } = manifest.tailwind.radius;

/** 与明暗、强调色无关的部分。 */
function metrics(): Record<string, number> {
  const tokens: Record<string, number> = {
    "radius.none": 0,
    "radius.sm": inset,
    "radius.md": control,
    "radius.lg": control,
    "radius.xl": container,
    "radius.full": 9999,
    "components.button.radius": control,
    "components.input.radius": control,
    "components.dialog.radius": container,
    "components.card.radius": container,
    "components.badge.radius": inset,
    "components.navItem.radius": control,
    "components.progress.radius": 9999,
    "components.progress.height": 4,
    "components.taskRow.radius": control,
    "components.checkbox.radius": inset,
    "components.tab.radius": control,
    "components.menu.radius": control,
    "components.tooltip.radius": inset,
    "spacing.xxs": 2,
    "spacing.xs": 4,
    "spacing.sm": 8,
    "spacing.md": 12,
    "spacing.lg": 16,
    "spacing.xl": 24,
    "spacing.xxl": 32,
    "stroke.thin": 1,
    "stroke.strong": 2,
    "focusRing.width": 2,
    "focusRing.offset": 2,
    "icon.sm": 16,
    "icon.md": 20,
    "icon.lg": 24,
    "density.control": touchSize,
    "density.navRow": touchSize,
    "density.toolbarButton": touchSize,
    "density.titleBar": 56,
    "density.statusBar": 32,
    "density.statusControl": 32,
    "density.sectionHeader": 32,
    "density.taskRow": 72,
    "density.taskRowCompact": 56,
    "density.checkMark": 22,
  };
  const { fontSize } = manifest.tailwind;
  const text = (name: string, [size, ratio]: number[], weight: number): void => {
    tokens[`typography.${name}.size`] = size!;
    tokens[`typography.${name}.lineHeight`] = Math.round(size! * ratio!);
    tokens[`typography.${name}.weight`] = weight;
  };
  text("xs", fontSize.caption, 400);
  text("sm", fontSize.meta, 400);
  text("md", fontSize.body, 400);
  text("lg", fontSize["body-strong"], 600);
  text("xl", fontSize.heading, 600);
  text("caption", fontSize.caption, 400);
  text("title", fontSize.title, 700);
  text("monoMd", fontSize.meta, 400);
  return tokens;
}

const METRICS = metrics();

export type ThemeValues = Omit<ThemeSnapshot, "revision">;

/** 此刻的主题；在绑定里读取，明暗与强调色变化时更新。 */
export function readTheme(): ThemeValues {
  const tokens: ThemeSnapshot["tokens"] = { ...METRICS };
  for (const [name, source] of Object.entries(COLORS)) tokens[`colors.${name}`] = token(source);
  return { dark: colorScheme() === "dark", tokens };
}

let revision = 0;

/** 编上版本号；每发出一份递增。 */
export function stampTheme(theme: ThemeValues): ThemeSnapshot {
  revision += 1;
  return { revision, ...theme };
}
