// 文字：字号档、语义色、等宽数字与省略方式集中在这里，页面不直接写字号类。
import type { JSX } from "nsh";
import { Text as BaseText } from "nsh";
import { maxFontScale } from "../theme/tokens";

export type TextVariant = "metric" | "title" | "heading" | "body-strong" | "body" | "meta" | "caption" | "tab";

export type TextTone =
  | "default"
  | "muted"
  | "primary"
  | "success"
  | "warning"
  | "destructive"
  /** 实心强调底、实心危险底上的文字。 */
  | "on-primary"
  | "on-destructive"
  /** 沿用外层的文字色。 */
  | "inherit";

export interface TextProps {
  /** 字号档，默认 `body`。`title` 与 `heading` 对读屏是标题。 */
  variant?: TextVariant;
  tone?: TextTone;
  weight?: "regular" | "medium" | "strong";
  /** 等宽数字；会变化的数值都要开。 */
  numeric?: boolean;
  /** 对读屏是标题（分组标题等小字号标题用）。 */
  header?: boolean;
  /** 最多行数，超出省略。 */
  lines?: number;
  /** 省略位置，默认末尾；文件名用 `middle` 保留扩展名（只对单行有效）。 */
  ellipsis?: "end" | "middle";
  /** 一行放不下时先缩小字号，值是最小倍数（0-1）；用于标题与导航文字，要同时给 `lines`。 */
  fit?: number;
  /** 系统字号的放大上限；只给高度固定的标题栏、底部栏用。 */
  maxScale?: number;
  align?: "start" | "center" | "end";
  selectable?: boolean;
  class?: string;
  accessibilityLabel?: string;
  testID?: string;
  children?: JSX.Element;
}

const VARIANTS: Record<TextVariant, string> = {
  metric: "text-metric font-semibold tabular-nums",
  title: "text-title font-bold",
  heading: "text-heading font-semibold",
  "body-strong": "text-body-strong font-semibold",
  body: "text-body",
  meta: "text-meta",
  caption: "text-caption font-medium",
  tab: "text-tab font-semibold",
};

/** 语义文字色；图标用同一张表。 */
export const TONES: Record<TextTone, string> = {
  default: "text-foreground",
  muted: "text-muted-foreground",
  primary: "text-primary",
  success: "text-success",
  warning: "text-warning",
  destructive: "text-destructive",
  "on-primary": "text-primary-foreground",
  "on-destructive": "text-destructive-foreground",
  inherit: "",
};

const WEIGHTS = { regular: "font-normal", medium: "font-medium", strong: "font-semibold" };
const ALIGNS = { start: "text-left", center: "text-center", end: "text-right" };

function classOf(props: TextProps): string {
  let classes = `${VARIANTS[props.variant ?? "body"]} ${TONES[props.tone ?? "default"]}`;
  if (props.weight) classes += ` ${WEIGHTS[props.weight]}`;
  if (props.numeric) classes += " tabular-nums";
  if (props.align) classes += ` ${ALIGNS[props.align]}`;
  if (props.selectable) classes += " select-text";
  return props.class ? `${classes} ${props.class}` : classes;
}

function scaleCap(variant: TextVariant | undefined): number | undefined {
  return variant === "metric" || variant === "title" ? maxFontScale[variant] : undefined;
}

export function Text(props: TextProps): JSX.Element {
  return (
    <BaseText
      class={classOf(props)}
      style={{ numberOfLines: props.lines ?? 0, textOverflow: props.ellipsis === "middle" ? "ellipsis-middle" : "ellipsis" }}
      adjustsFontSizeToFit={props.fit !== undefined}
      minimumFontScale={props.fit}
      maxFontSizeMultiplier={props.maxScale ?? scaleCap(props.variant)}
      role={props.header || props.variant === "title" || props.variant === "heading" ? "header" : undefined}
      accessibilityLabel={props.accessibilityLabel}
      testID={props.testID}
    >
      {props.children}
    </BaseText>
  );
}

export interface StatusLineProps {
  /** 状态，按 `tone` 着色；文字本身就要说清楚。 */
  status: string;
  tone?: TextTone;
  /** 状态后面的补充，用「 · 」隔开。 */
  note?: string;
  testID?: string;
}

/** 名称下面的一行：醒目的状态，加上次要的补充。 */
export function StatusLine(props: StatusLineProps): JSX.Element {
  return (
    <Text variant="meta" tone="muted" numeric testID={props.testID}>
      <BaseText class={`font-medium ${TONES[props.tone ?? "default"]}`}>{props.status}</BaseText>
      {props.note ? ` · ${props.note}` : ""}
    </Text>
  );
}
