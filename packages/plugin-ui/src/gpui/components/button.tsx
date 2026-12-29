// `Button`：gpui-base（无样式，脚本自己排版）与 gpui-component（带外观）两种。
// 不用 `nsh/base` 的 Button：它的 `onPress` 不带指针信息，拼不出 `ClickEvent`。
import { computed, Image, signal, Text, View, type ViewStyle } from "nsh";
import { theme as uiTheme, withAlpha } from "../../ui";
import { resolveAsset } from "../assets";
import type { Element } from "../element";
import { phone } from "../phone";
import type { JSX } from "nsh";
import { Kids } from "../render/draw";
import { bubble, pointer, signatureOf } from "../render/events";
import { PressLayer } from "../render/press";
import { textStyle } from "../render/text";
import type { Style } from "../style";
import { colors, hosted } from "../theme";
import { component, type DrawProps, elementId, type Method, provide, record } from "./registry";

type Press = Parameters<typeof pointer>[0] & { clickCount: number };

/** 按钮总是可按：没有自己的处理器时也要把点击冒泡给祖先。 */
function press(props: DrawProps, disabled: () => boolean) {
  return (e: Press) => {
    if (!disabled()) bubble(props.node(), "on_click", { click_count: e.clickCount, ...pointer(e, undefined) }, signatureOf(e));
  };
}

function BaseButtonView(props: DrawProps) {
  const disabled = () => props.node().props.disabled === true;
  return (
    <View
      {...props.frame.events}
      role="button"
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      disabled={disabled()}
      accessibilityLabel={props.node().props.accessibility_label as string | undefined}
      accessibilityState={{ disabled: disabled(), selected: props.node().props.selected === true }}
      onPress={press(props, disabled)}
      style={{ flexShrink: 1, ...props.frame.style }}
      hoverStyle={disabled() ? undefined : props.frame.hoverStyle}
      activeStyle={disabled() ? undefined : props.frame.activeStyle}
      focusStyle={props.frame.focusStyle}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
      <PressLayer node={props.node} swallow={disabled()} />
    </View>
  );
}

/** `button/button.rs` 的尺寸表：高、左右内边距（compact 另有）、字号（`button_text_size`）、图标。 */
export const SIZES = {
  xsmall: { height: 20, padding: 4, compact: 4, font: 12, gap: 4, icon: 12 },
  small: { height: 24, padding: 8, compact: 6, font: 14, gap: 4, icon: 14 },
  medium: { height: 32, padding: 10, compact: 8, font: 14, gap: 8, icon: 16 },
  large: { height: 32, padding: 12, compact: 8, font: 16, gap: 8, icon: 24 },
} as const;
export type ComponentSize = keyof typeof SIZES;

export function componentSize(value: unknown): ComponentSize {
  if (typeof value === "string" && value in SIZES) return value as ComponentSize;
  throw new TypeError(`size must be xsmall, small, medium or large; got ${JSON.stringify(value)}`);
}

export interface ButtonLook {
  background: string;
  foreground: string;
  border: string;
  hover: string;
  active: string;
}

const CLEAR = "#00000000";

/** 配色照 `ButtonVariant` 与 `theme/schema.rs` 的缺省：语义色是浅底加同色字，主按钮实底。 */
export function buttonLook(variant: string, outline: boolean): ButtonLook {
  const c = colors();
  const tint = uiTheme().color;
  // 描边样式：10% 底、同色字、40% 边框。
  const outlined = (fill: string, foreground: string, border = withAlpha(fill, 0.4)): ButtonLook => ({
    background: withAlpha(fill, 0.1),
    foreground,
    border,
    hover: withAlpha(fill, 0.2),
    active: withAlpha(fill, 0.4),
  });
  const semantic = (fill: string): ButtonLook =>
    outline
      ? outlined(fill, fill)
      : { background: withAlpha(fill, 0.2), foreground: fill, border: withAlpha(fill, 0.2), hover: withAlpha(fill, 0.3), active: withAlpha(fill, 0.4) };
  switch (variant) {
    case "primary":
      return outline
        ? outlined(c.primary, c.primary, c.primary)
        : { background: c.primary, foreground: c.primary_foreground, border: c.primary, hover: withAlpha(c.primary, 0.9), active: withAlpha(c.primary, 0.8) };
    case "secondary":
      return outline
        ? outlined(c.secondary, c.secondary_foreground, c.border)
        : { background: c.secondary, foreground: c.secondary_foreground, border: c.border, hover: withAlpha(c.secondary, 0.9), active: withAlpha(c.secondary, 0.8) };
    case "danger":
      return hosted() && !outline
        ? { background: c.destructive, foreground: c.destructive_foreground, border: c.destructive, hover: withAlpha(c.destructive, 0.9), active: withAlpha(c.destructive, 0.8) }
        : semantic(c.destructive);
    case "success":
      return semantic(tint.success);
    case "warning":
      return semantic(tint.warning);
    case "info":
      return semantic(tint.info);
    case "ghost":
      return { background: CLEAR, foreground: c.secondary_foreground, border: CLEAR, hover: c.secondary, active: c.secondary };
    case "link":
      return { background: CLEAR, foreground: c.primary, border: CLEAR, hover: CLEAR, active: CLEAR };
    case "text":
      return { background: CLEAR, foreground: withAlpha(c.foreground, 0.9), border: CLEAR, hover: CLEAR, active: CLEAR };
    default:
      return { background: c.background, foreground: c.foreground, border: c.input, hover: withAlpha(c.input, 0.5), active: withAlpha(c.input, 0.7) };
  }
}

const SPIN_EASE = { linear: "linear", ease_in_out: "ease-in-out", ease_out_quint: "cubic-bezier(0.22, 1, 0.36, 1)" } as const;
export type SpinEase = keyof typeof SPIN_EASE;

/** 加载图标：默认旋转 `loader`，0.8 秒一圈（`spinner.rs`）。 */
export function LoaderIcon(props: { size: number; color: string; icon?: string; ease?: SpinEase }) {
  return (
    <View
      style={{
        width: props.size,
        height: props.size,
        flexShrink: 0,
        animationName: "spin",
        animationDuration: 800,
        animationTimingFunction: SPIN_EASE[props.ease ?? "ease_in_out"],
        animationIterationCount: "infinite",
      }}
    >
      <Image src={resolveAsset(`icons/${props.icon ?? "loader"}.svg`)} style={{ width: props.size, height: props.size, tintColor: props.color }} />
    </View>
  );
}

/**
 * 单行标签。NSH 按可折行算它的最小宽度，手机上求内容需要多宽时按钮会被算窄，
 * 所以把实际排出的宽度记成最小宽度；换了文字就重新量。
 */
function ButtonLabel(props: { text: string; ink: Style }) {
  const width = signal(0);
  return (
    <Text
      style={{ ...(textStyle({ ...props.ink, numberOfLines: 1 }) as ViewStyle), minWidth: width() }}
      onLayout={({ bounds }) => width.set(bounds.size.width)}
    >
      {props.text}
    </Text>
  );
}

/** 带外观按钮的共同实现；`InputGroupButton` 也用它。 */
export function StyledButton(props: DrawProps & { icon?: () => string | undefined; iconView?: (color: () => string) => unknown }) {
  const p = () => props.node().props;
  const size = () => SIZES[(p().size as ComponentSize | undefined) ?? "medium"];
  const variantName = () => (p().variant as string | undefined) ?? "default";
  const look = computed(() => buttonLook(variantName(), p().outline === true));
  const off = () => p().disabled === true || p().loading === true;
  const label = () => p().label as string | undefined;
  const iconOnly = () => !!props.icon?.() && label() === undefined && props.node().kids.length === 0;
  const ink = computed(() => {
    const own = props.ink();
    const script = props.node().style;
    return {
      ...own,
      color: (script.color as string | undefined) ?? look().foreground,
      fontSize: (script.fontSize as number | undefined) ?? size().font,
      lineHeight: undefined,
      lineHeightRatio: (script.lineHeightRatio as number | undefined) ?? 1.25,
      fontWeight: (script.fontWeight as number | undefined) ?? 400,
      underline: variantName() === "link" || own.underline,
    };
  });
  const padding = () => (p().compact === true ? size().compact : iconOnly() ? 0 : size().padding);
  // 只有默认样式与描边样式画边框。
  const bordered = () => variantName() === "default" || p().outline === true;
  return (
    <View
      {...props.frame.events}
      role="button"
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      disabled={off()}
      accessibilityState={{ disabled: off(), busy: p().loading === true }}
      accessibilityLabel={(p().accessibility_label as string | undefined) ?? label() ?? (p().tooltip as string | undefined)}
      onPress={press(props, off)}
      style={{
        flexDirection: "row",
        flexShrink: 0,
        alignItems: "center",
        justifyContent: "center",
        columnGap: size().gap,
        height: size().height,
        paddingLeft: padding(),
        paddingRight: padding(),
        ...(p().compact === true && !iconOnly() ? { minWidth: size().height } : null),
        ...(iconOnly() ? { width: size().height } : null),
        borderRadius: uiTheme().radius.md,
        borderWidth: bordered() ? 1 : 0,
        borderColor: look().border,
        backgroundColor: look().background,
        opacity: p().disabled === true ? 0.5 : p().loading === true ? 0.8 : 1,
        ...props.frame.style,
      }}
      hoverStyle={off() ? undefined : ({ backgroundColor: look().hover, ...props.frame.hoverStyle } as ViewStyle)}
      activeStyle={off() ? undefined : ({ backgroundColor: look().active, ...props.frame.activeStyle } as ViewStyle)}
      focusVisibleStyle={{ boxShadow: `0 0 0 2px ${withAlpha(uiTheme().color.ring, 0.55)}` }}
    >
      <If when={p().loading === true} else={props.iconView?.(() => ink().color as string) as JSX.Element}>
        <LoaderIcon size={size().icon} color={ink().color as string} />
      </If>
      <If when={label() !== undefined}>
        <If when={phone} else={<Text style={textStyle({ ...ink(), numberOfLines: 1 }) as ViewStyle}>{label()}</Text>}>
          <Each of={[label()!]} key={(text) => text}>
            {(text) => <ButtonLabel text={text()} ink={ink()} />}
          </Each>
        </If>
      </If>
      <Kids of={() => props.node().kids} ink={ink} />
      {/* 原生带外观按钮按下时 `prevent_default`；禁用与加载中吞掉按下。 */}
      <PressLayer node={props.node} keepFocus swallow={off()} />
    </View>
  );
}

const variant = (name: string): Method =>
  function (this: Element) {
    this.node.props.variant = name;
    return this;
  };

export const buttonMethods: Record<string, Method> = {
  label: record("label", ""),
  loading: record("loading"),
  compact: record("compact"),
  outline: record("outline"),
  size: function (this: Element, value: unknown) {
    this.node.props.size = componentSize(value);
    return this;
  },
  primary: variant("primary"),
  secondary: variant("secondary"),
  danger: variant("danger"),
  success: variant("success"),
  warning: variant("warning"),
  ghost: variant("ghost"),
  link: variant("link"),
};

const base = component("base.Button", { draw: BaseButtonView });
const styled = component("component.Button", { draw: StyledButton, methods: buttonMethods });

provide("gpui-base", { Button: { new: (id: unknown) => base(elementId(id)) } });
provide("gpui-component", { Button: { new: (id: unknown) => styled(elementId(id)) } });
