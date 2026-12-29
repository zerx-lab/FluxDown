// 本组共用的绘制辅助：部件默认文字样式、语义色。
import { computed, type ViewStyle } from "nsh";
import { theme as uiTheme } from "../../../ui";
import { splitStyle, textStyle } from "../../render/text";
import type { Style } from "../../style";
import { hostTheme, theme } from "../../theme";
import type { DrawProps } from "../registry";

/** 部件默认文字样式盖住继承值；脚本写在本节点上的文字样式仍然优先。 */
export const inked = (props: DrawProps, defaults: () => Style) =>
  computed(() => ({ ...props.ink(), ...defaults(), ...splitStyle(props.node().style).text }));

/** 级联文字样式 → 可直接写进 JSX 的 Text 样式。 */
export const label = (style: Style) => textStyle(style) as ViewStyle;

export const radius = () => uiTheme().radius;

/** `gpui-component` 默认主题的语义色（亮 / 暗）；宿主给了同名令牌时以宿主为准。 */
const SEMANTIC = {
  success: ["#22c55e", "#4ade80"],
  warning: ["#eab308", "#facc15"],
  info: ["#06b6d4", "#22d3ee"],
} as const;
export type SemanticTone = keyof typeof SEMANTIC;

export function semantic(tone: SemanticTone): string {
  const host = hostTheme().tokens[`colors.${tone}`];
  return typeof host === "string" ? host : SEMANTIC[tone][theme().is_dark ? 1 : 0];
}
/** `title_bar` / `status_bar` 底色；宿主给了 surface 令牌时用它。 */
export function barBackground(): string {
  const host = hostTheme().tokens["colors.surface"];
  return typeof host === "string" ? host : theme().is_dark ? "#171717" : "#f8f8f8";
}
/** 默认主题亮色下语义底色配近白字；暗色与宿主自定义色由调用方按亮度挑字色。 */
export const isDefaultLight = (tone: SemanticTone) => !theme().is_dark && typeof hostTheme().tokens[`colors.${tone}`] !== "string";
