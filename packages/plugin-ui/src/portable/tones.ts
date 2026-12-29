// 色调 → 主题色（`native/protocol/src/plugin_view_tones.json`）。
import { type ColorName, theme } from "../ui";

export const TONES: Record<string, ColorName> = {
  neutral: "foreground",
  accent: "primary",
  success: "success",
  warning: "warning",
  danger: "destructive",
  info: "info",
  muted: "mutedForeground",
};

export function toneColor(tone: unknown): string {
  const name = typeof tone === "string" && Object.hasOwn(TONES, tone) ? TONES[tone]! : "foreground";
  return theme().color[name];
}
