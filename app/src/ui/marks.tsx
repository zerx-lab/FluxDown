// 小件：分隔线、角标、状态点、加载占位、转圈。
import type { JSX } from "nsh";
import { pixelRatio, View } from "nsh";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { uiStrings } from "./strings";
import { Text, type TextTone } from "./Text";
import type { StatusTone } from "./types";

/** 一条物理像素宽的线。 */
export function hairline(): number {
  return 1 / pixelRatio();
}

export interface DividerProps {
  /** 起点缩进（点）；行之间的线从文字起点开始。 */
  inset?: number;
}

export function Divider(props: DividerProps): JSX.Element {
  return <View class="self-stretch bg-border" style={{ height: hairline(), marginLeft: props.inset ?? 0 }} />;
}

export type BadgeTone = "neutral" | "primary" | "success" | "warning" | "error";

export interface BadgeProps {
  label: string;
  tone?: BadgeTone;
  icon?: IconName;
}

const BADGE_BACKGROUNDS: Record<BadgeTone, string> = {
  neutral: "bg-muted",
  primary: "bg-primary-soft",
  success: "bg-success-soft",
  warning: "bg-warning-soft",
  error: "bg-destructive-soft",
};

const BADGE_ICONS: Record<BadgeTone, TextTone> = {
  neutral: "muted",
  primary: "primary",
  success: "success",
  warning: "warning",
  error: "destructive",
};

/** 角标：文字说明状态，底色只是加强。 */
export function Badge(props: BadgeProps): JSX.Element {
  return (
    <View class={`shrink-0 flex-row items-center gap-1 self-start rounded-inset px-2 py-0.5 ${BADGE_BACKGROUNDS[props.tone ?? "neutral"]}`}>
      <If when={props.icon}>{(name) => <Icon name={name()} size={14} tone={BADGE_ICONS[props.tone ?? "neutral"]} />}</If>
      <Text variant="caption" numeric>
        {props.label}
      </Text>
    </View>
  );
}

export interface StatusDotProps {
  status: StatusTone;
  /** 旁边没有状态文字时必须给出。 */
  accessibilityLabel?: string;
}

/** 状态点：实心、空心、三角、叉各不相同，不只靠颜色区分。 */
export function StatusDot(props: StatusDotProps): JSX.Element {
  const icon = (): { name: IconName; tone: TextTone } | undefined => {
    if (props.status === "warning") return { name: "triangle-alert", tone: "warning" };
    if (props.status === "error") return { name: "circle-x", tone: "destructive" };
    return undefined;
  };
  const dot = () => {
    if (props.status === "active") return "bg-primary";
    if (props.status === "success") return "bg-success";
    if (props.status === "busy") return "border-2 border-primary animate-pulse motion-reduce:animate-none";
    return "border-2 border-muted-foreground";
  };
  return (
    <View
      class="size-3.5 shrink-0 items-center justify-center"
      accessible={props.accessibilityLabel !== undefined}
      role={props.accessibilityLabel === undefined ? undefined : "image"}
      accessibilityLabel={props.accessibilityLabel}
    >
      <If when={icon()} else={<View class={`size-2.5 rounded-full ${dot()}`} />}>
        {(mark) => <Icon name={mark().name} size={14} tone={mark().tone} />}
      </If>
    </View>
  );
}

export interface SkeletonProps {
  /** 点数或百分比，默认占满。 */
  width?: number | `${number}%`;
  height?: number;
  circle?: boolean;
}

/** 加载占位；外层保持真实布局，超过 300 ms 才显示。整块占位只读一次，由外层给出名称。 */
export function Skeleton(props: SkeletonProps): JSX.Element {
  return (
    <View
      class={`bg-muted animate-pulse motion-reduce:animate-none ${props.circle ? "rounded-full" : "rounded-inset"}`}
      style={{ width: props.width ?? "100%", height: props.height ?? 16 }}
      accessibilityElementsHidden
    />
  );
}

export interface SpinnerProps {
  size?: 16 | 20 | 24;
  tone?: TextTone;
  /** 读屏名称，默认「正在加载」；按钮内部传 null 由按钮自己报告忙碌。 */
  accessibilityLabel?: string | null;
}

export function Spinner(props: SpinnerProps): JSX.Element {
  return (
    <View
      class="shrink-0 animate-spin motion-reduce:animate-pulse"
      accessible={props.accessibilityLabel !== null}
      role={props.accessibilityLabel === null ? undefined : "progressbar"}
      accessibilityLabel={props.accessibilityLabel === null ? undefined : (props.accessibilityLabel ?? uiStrings().loading)}
    >
      <Icon name="loader-circle" size={props.size ?? 20} tone={props.tone ?? "inherit"} />
    </View>
  );
}
