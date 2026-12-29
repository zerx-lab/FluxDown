// 按钮：文字按钮、图标按钮、圆形按钮。都可以直接作为菜单的触发件（此时不传 `onPress`）。
import type { JSX } from "nsh";
import { context, platform, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { Icon, SwapIcon } from "./Icon";
import type { IconName } from "./icons.gen";
import { type ButtonLook, glassLook } from "./ios/controlsButton";
import { describeTrigger } from "./ios/menusTrigger";
import { Spinner } from "./marks";
import { PRESS, PRESS_ICON, PRESS_WIDE } from "./press";
import { Text } from "./Text";

/** `tonal`：仍是主按钮，但此刻不催用户按它，如正在下载时的「暂停」。 */
export type ButtonVariant = "primary" | "tonal" | "secondary" | "ghost" | "destructive";

export interface ButtonProps {
  /** 动词开头。 */
  label: string;
  onPress?: () => void;
  /** 默认 `primary`；一屏只有一个主按钮。 */
  variant?: ButtonVariant;
  icon?: IconName;
  /** 正在执行：显示转圈并拒绝再次按下。 */
  busy?: boolean;
  disabled?: boolean;
  /** 占满一行。 */
  block?: boolean;
  /** `sm` 画得矮一些，触控区仍是 48。 */
  size?: "md" | "sm";
  /**
   * 详情页的主控按钮：强调色的面有高光与亮边，播放与暂停是实心图形，图形随状态变化时带过渡。
   * 一页最多一个；不要用在会复用的列表行里。
   */
  hero?: boolean;
  accessibilityHint?: string;
  testID?: string;
}

const VARIANTS: Record<ButtonVariant, string> = {
  primary: "bg-primary text-primary-foreground active:bg-primary/85",
  tonal: "bg-primary-soft text-primary active:bg-primary/20",
  secondary: "bg-muted text-foreground active:bg-border",
  ghost: "text-primary active:bg-primary-soft",
  destructive: "bg-destructive text-destructive-foreground active:bg-destructive/85",
};

const SIZES = { md: "min-h-12 px-5 py-3", sm: "min-h-9 min-w-12 px-3 py-1.5" };

const SHAPE = platform.os === "ios" ? "rounded-full" : "rounded-control";

/** 闭合的图形才能填满。 */
const heroWeight = (name: IconName) => (name === "play" || name === "pause" ? "solid" : undefined);

/** 只照亮上半，文字所在的中间几乎不变淡，对比度不受影响。 */
const HERO_LIGHT = "linear-gradient(to bottom, rgb(255 255 255 / 0.26), rgb(255 255 255 / 0.04) 48%, rgb(0 0 0 / 0) 60%, rgb(0 0 0 / 0.08))";
const HERO_SHADOW = "0 4px 12px color-mix(in srgb, var(--primary) 28%, transparent)";

/** 主控按钮表面的光，垫在图标与文字下面。 */
function HeroLight(): JSX.Element {
  return (
    <View
      class={`absolute inset-0 border ${SHAPE}`}
      style={{ backgroundImage: HERO_LIGHT, borderColor: "rgb(255 255 255 / 0.24)", pointerEvents: "none" }}
    />
  );
}

/**
 * 按钮浮在滚动内容上。页面与面板的操作区容器给 `true`，里面的 `Button` 与 `RoundButton` 在 iOS 画成玻璃，调用方不用改；
 * 自己就是一块玻璃的工具条给 `false`，不把玻璃叠在玻璃上。Android 不看它。
 */
export const FloatingActions = context(false);

export function Button(props: ButtonProps): JSX.Element {
  describeTrigger(() => ({ label: props.label, hint: props.accessibilityHint, disabled: props.disabled === true || props.busy === true }));
  const glass = platform.os === "ios" && FloatingActions();
  const lit = () => props.hero === true && (props.variant ?? "primary") === "primary" && props.disabled !== true;
  const look = (): ButtonLook => {
    const variant = props.variant ?? "primary";
    if (glass) return glassLook(variant, props.disabled === true);
    return {
      classes: `${props.block ? PRESS_WIDE : PRESS} ${VARIANTS[variant]} ${props.disabled ? "opacity-40" : ""}`,
      style: lit() ? { boxShadow: HERO_SHADOW } : undefined,
    };
  };
  return (
    <BaseButton
      onPress={() => props.onPress?.()}
      disabled={props.disabled || props.busy}
      busy={props.busy}
      hitSlop={props.size === "sm" ? { top: 6, bottom: 6 } : 0}
      accessibilityLabel={props.label}
      accessibilityHint={props.accessibilityHint}
      testID={props.testID}
      class={`max-w-full shrink-0 flex-row items-center justify-center gap-2 ${SHAPE} ${SIZES[props.size ?? "md"]} ${look().classes} ${props.block ? "self-stretch" : ""}`}
      style={look().style}
    >
      <If when={lit()}>
        <HeroLight />
      </If>
      <If
        when={props.busy}
        else={
          <If when={props.icon}>
            {(name) => (
              <If when={props.hero} else={<Icon name={name()} size={20} />}>
                <SwapIcon name={name()} size={20} weight={heroWeight} />
              </If>
            )}
          </If>
        }
      >
        <Spinner size={20} accessibilityLabel={null} />
      </If>
      <Text tone="inherit" variant={props.size === "sm" ? "meta" : "body"} weight="strong" align="center" class="min-w-0 shrink">
        {props.label}
      </Text>
    </BaseButton>
  );
}

export interface IconButtonProps {
  icon: IconName;
  /** 读屏名称。 */
  label: string;
  onPress?: () => void;
  /** 按下，以及这次按下结束（松开、滑开或被打断）；给按住连续动作的按钮用。 */
  onPressDown?: () => void;
  onPressUp?: () => void;
  tone?: "default" | "muted" | "primary" | "destructive";
  /** 开关式按钮的当前状态（如筛选已打开）。 */
  selected?: boolean;
  /** 上方靠行尾的圆点，含义写进 `label`。 */
  dot?: boolean;
  busy?: boolean;
  disabled?: boolean;
  accessibilityHint?: string;
  testID?: string;
}

/** 48 见方的图标按钮，没有底色。 */
export function IconButton(props: IconButtonProps): JSX.Element {
  describeTrigger(() => ({ label: props.label, hint: props.accessibilityHint, disabled: props.disabled === true || props.busy === true }));
  return (
    <BaseButton
      onPress={() => props.onPress?.()}
      onPressDown={props.onPressDown}
      onPressUp={props.onPressUp}
      disabled={props.disabled || props.busy}
      busy={props.busy}
      selected={props.selected}
      accessibilityLabel={props.label}
      accessibilityHint={props.accessibilityHint}
      testID={props.testID}
      class={`size-12 shrink-0 items-center justify-center rounded-full ${PRESS_ICON} active:bg-foreground/8 selected:bg-primary-soft disabled:opacity-40`}
    >
      <If when={props.busy} else={<Icon name={props.icon} size={24} tone={props.selected ? "primary" : (props.tone ?? "default")} />}>
        <Spinner size={20} tone="muted" accessibilityLabel={null} />
      </If>
      <If when={props.dot}>
        <View class="absolute end-2.5 top-2.5 size-2 rounded-full bg-primary" />
      </If>
    </BaseButton>
  );
}

export interface RoundButtonProps {
  icon: IconName;
  /** 读屏名称。 */
  label: string;
  onPress?: () => void;
  /** 默认 `soft`：弱强调底；`primary` 只给新建按钮。 */
  tone?: "primary" | "soft" | "muted";
  /** 直径，默认 44（触控区补到 48）。 */
  size?: 44 | 48 | 56;
  busy?: boolean;
  disabled?: boolean;
  accessibilityHint?: string;
  testID?: string;
}

const ROUND_TONES = {
  primary: "bg-primary text-primary-foreground active:bg-primary/85",
  soft: "bg-primary-soft text-primary",
  muted: "bg-muted text-foreground active:bg-border",
};

/** 圆形按钮；玻璃的按压由系统给出。 */
export function RoundButton(props: RoundButtonProps): JSX.Element {
  describeTrigger(() => ({ label: props.label, hint: props.accessibilityHint, disabled: props.disabled === true || props.busy === true }));
  const glass = platform.os === "ios" && FloatingActions();
  const look = (): ButtonLook => {
    if (glass) return glassLook(props.tone === "primary" ? "primary" : "secondary", props.disabled === true);
    return { classes: `${PRESS} disabled:opacity-40 ${ROUND_TONES[props.tone ?? "soft"]}` };
  };
  return (
    <BaseButton
      onPress={() => props.onPress?.()}
      disabled={props.disabled || props.busy}
      busy={props.busy}
      hitSlop={(props.size ?? 44) < 48 ? 2 : 0}
      accessibilityLabel={props.label}
      accessibilityHint={props.accessibilityHint}
      testID={props.testID}
      class={`shrink-0 items-center justify-center rounded-full ${look().classes}`}
      style={{ ...look().style, width: props.size ?? 44, height: props.size ?? 44 }}
    >
      <If when={props.busy} else={<Icon name={props.icon} size={(props.size ?? 44) >= 56 ? 24 : 20} />}>
        <Spinner size={20} accessibilityLabel={null} />
      </If>
    </BaseButton>
  );
}
