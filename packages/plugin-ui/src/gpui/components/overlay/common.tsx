// 本组共用：参数校验、类型化子节点、浮层外观与触发按钮。
import { type Accessor, Image, Text, View, type ViewStyle } from "nsh";
import type { JSX } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import { resolveAsset } from "../../assets";
import { Element, type Node, unwrap } from "../../element";
import { modifiers } from "../../keymap";
import type { Style } from "../../style";
import { textStyle } from "../../render/text";
import { colors, params } from "../../theme";
import { buttonLook, type ComponentSize, componentSize, SIZES } from "../button";
import { listen, type Method } from "../registry";

export const words = (en: string, cn: string) => ((params.locale ?? "").startsWith("zh") ? cn : en);

// ---- 参数校验：信息与 gpui-shell 的方法描述符一致。

export function nonEmpty(value: unknown, message: string): string {
  if (typeof value !== "string" || !value.trim()) throw new TypeError(message);
  return value;
}

export function callback<T>(value: T, message: string): T {
  if (typeof value !== "function") throw new TypeError(message);
  return value;
}

const store = (prop: string, check: (value: unknown, api: string) => unknown, api: string): Method =>
  function (this: Element, value: unknown) {
    this.node.props[prop] = check(value, api);
    return this;
  } as Method;

export const flag = (owner: string, name: string): Method =>
  store(name, (v, api) => {
    if (typeof v !== "boolean") throw new TypeError(`${api}(value) expects a boolean`);
    return v;
  }, `${owner}.${name}`);

export const string = (owner: string, name: string): Method =>
  store(name, (v, api) => {
    if (typeof v !== "string") throw new TypeError(`${api}(text) expects a string`);
    return v;
  }, `${owner}.${name}`);

export const text = (owner: string, name: string): Method =>
  store(name, (v, api) => nonEmpty(v, `${api}(text) expects non-empty text`), `${owner}.${name}`);

export const oneOf = (owner: string, name: string, allowed: readonly string[], prop = name): Method =>
  store(prop, (v, api) => {
    if (typeof v !== "string" || !allowed.includes(v)) throw new TypeError(`${api} expects ${allowed.join(", ")}; got ${JSON.stringify(v)}`);
    return v;
  }, `${owner}.${name}`);

export const sizeMethod: Method = function (this: Element, value: unknown) {
  this.node.props.size = componentSize(value);
  return this;
} as Method;

export const index = (owner: string, name: string): Method =>
  store(name, (v, api) => {
    if (!Number.isInteger(v) || (v as number) < 0) throw new TypeError(`${api}(index) expects a non-negative integer`);
    return v;
  }, `${owner}.${name}`);

export const positive = (owner: string, name: string): Method =>
  store(name, (v, api) => {
    if (!Number.isInteger(v) || (v as number) < 1) throw new TypeError(`${api}(${name}) expects a positive integer`);
    return v;
  }, `${owner}.${name}`);

export const pixels = (owner: string, name: string): Method =>
  store(name, (v, api) => {
    if (typeof v !== "number" || !Number.isFinite(v) || v <= 0) throw new TypeError(`${api} expects positive finite pixels`);
    return v;
  }, `${owner}.${name}`);

export const on = (owner: string, name: string): Method => {
  const record = listen(name);
  return function (this: Element, handler: unknown) {
    callback(handler, `${owner}.${name}(callback) expects a callback`);
    return record.call(this, handler as never);
  } as Method;
};

/** 类型声明里 `never` 的方法：与 gpui-shell 一样在调用处拒绝。 */
const NEVER = ["disabled", "selected", "on_click", "role", "transition", "spring", "loop", "frames", "spin"] as const;

export function refuse(owner: string, ...allowed: string[]): Record<string, Method> {
  const out: Record<string, Method> = {};
  for (const name of NEVER)
    if (!allowed.includes(name))
      out[name] = (() => {
        throw new TypeError(`${owner} does not declare \`${name}\``);
      }) as Method;
  return out;
}

/** 插槽限制：组件不接受的具名插槽在调用处报错。 */
export const noSlots = (message: string, ...names: string[]): Record<string, Method> =>
  Object.fromEntries(
    names.map((name) => [
      name,
      (() => {
        throw new TypeError(message);
      }) as Method,
    ]),
  );

export const noChildren = (message: string): Method =>
  (() => {
    throw new TypeError(message);
  }) as Method;

/** 只承载数据、没有盒子的部件。 */
const DATA_PARTS: Readonly<Record<string, true>> = {
  Menu: true, MenuItem: true, MenuSeparator: true, NativeMenuItem: true, NativeMenuSeparator: true,
  CommandItem: true, CommandGroup: true, CommandSeparator: true, SidebarMenuItem: true,
};

export const partName = (node: Node): string | undefined =>
  node.kind.startsWith("component.") ? node.kind.slice("component.".length) : undefined;

/** `child(value)`：只接受指定部件，与 gpui-shell 的 require_child 同一句话。 */
export function typed(parent: string, ...allowed: string[]): Method {
  return function (this: Element, value: unknown) {
    const node = unwrap(value);
    const name = node && partName(node);
    if (!name || !allowed.includes(name))
      throw new TypeError(`${parent} accepts only registered ${allowed.join(" or ")} children; received ${name ?? "an ordinary element"}`);
    if (DATA_PARTS[name] && Object.keys(node.style).length)
      throw new TypeError(`${name} carries data rather than a box, so it does not implement Styled`);
    return Element.prototype.child.call(this, value);
  } as Method;
}

// ---- 绘制。

/** 原语的 `onPress` 不带指针信息：`ClickEvent` 的坐标给零点。 */
export const clickEvent = () => ({
  click_count: 1,
  position: { x: 0, y: 0 },
  local_position: { x: 0, y: 0 },
  bounds: { x: 0, y: 0, width: 0, height: 0 },
  modifiers: modifiers(),
});

/** 组件自己画可按元素时，外层盒子不再接点击与名字，免得读屏读到两个。 */
export function passive(events: Record<string, unknown>): Record<string, unknown> {
  const { onPress: _press, accessibilityLabel: _label, ...rest } = events;
  return rest;
}

export interface Entry {
  i: number;
  node: Node;
}

/** 按位置做键：节点每次重绘都换新，位置不变时组件实例保留。 */
export const indexed = (nodes: readonly Node[]): Entry[] => nodes.map((node, i) => ({ i, node }));

export function Glyph(props: { name: string; color: string; size?: number }) {
  return (
    <Image
      src={resolveAsset(`icons/${props.name}.svg`)}
      accessibilityElementsHidden
      style={{ width: props.size ?? 16, height: props.size ?? 16, flexShrink: 0, tintColor: props.color }}
    />
  );
}

/** 弹出层外观（菜单、下拉、popover、hover card 共用）。 */
export const popup = (): ViewStyle => ({
  backgroundColor: colors().surface,
  borderWidth: 1,
  borderColor: colors().border,
  borderRadius: uiTheme().radius.md,
  // `shadow_lg`，与 `popover_style` 一致。
  boxShadow: "0 10px 15px -3px #0000001a, 0 4px 6px -4px #0000001a",
  maxWidth: "100%",
  overflow: "hidden",
});

/** 弹出层里的文字不继承触发处的样式。 */
export const popupInk = (): Style => ({ color: colors().surface_foreground, fontSize: 14, lineHeightRatio: 1.618 });

export const focusRing = (): ViewStyle => ({ boxShadow: `0 0 0 2px ${withAlpha(colors().ring, 0.55)}` });

export function Label(props: { ink: Accessor<Style>; text: string | undefined; style?: Style }) {
  return (
    <Text style={textStyle({ ...props.ink(), ...props.style }) as ViewStyle}>{props.text ?? ""}</Text>
  );
}

export interface FaceProps {
  ink: Accessor<Style>;
  label?: string;
  variant?: string;
  outline?: boolean;
  size?: ComponentSize;
  disabled?: boolean;
  selected?: boolean;
  icon?: string;
  iconAfter?: string;
  testID?: string;
  accessibilityLabel?: string;
  style?: ViewStyle;
  /** 有处理器时自己就是按钮；没有时作为浮层原语的 `trigger`。 */
  onPress?: () => void;
  tooltip?: JSX.Element;
  /** 铺在内容之上的 `PressLayer`。 */
  layer?: JSX.Element;
}

/** 与 gpui-component 按钮同一套外观的触发按钮。 */
export function Face(props: FaceProps) {
  const look = () => buttonLook(props.variant ?? "default", props.outline === true);
  const size = () => SIZES[props.size ?? "medium"];
  // 同 `Button`：只有默认样式与描边样式画边框。
  const bordered = () => (props.variant ?? "default") === "default" || props.outline === true;
  const style = (): ViewStyle => ({
    flexDirection: "row",
    flexShrink: 1,
    minWidth: 0,
    alignItems: "center",
    justifyContent: "center",
    columnGap: size().gap,
    height: size().height,
    ...(props.label === undefined ? { width: size().height, flexShrink: 0 } : { paddingLeft: size().padding, paddingRight: size().padding }),
    borderRadius: uiTheme().radius.md,
    borderWidth: bordered() ? 1 : 0,
    borderColor: look().border,
    backgroundColor: props.selected ? look().active : look().background,
    opacity: props.disabled ? 0.5 : 1,
    ...props.style,
  });
  const hover = (): ViewStyle | undefined => (props.disabled ? undefined : { backgroundColor: look().hover });
  const content = () => (
    <>
      <If when={props.icon}>{(name) => <Glyph name={name()} color={look().foreground} size={size().icon} />}</If>
      <If when={props.label !== undefined}>
        <Label ink={props.ink} text={props.label} style={{ color: look().foreground, fontSize: size().font, lineHeight: undefined, lineHeightRatio: 1.25, fontWeight: 400, numberOfLines: 1, flexShrink: 1 }} />
      </If>
      <If when={props.iconAfter}>{(name) => <Glyph name={name()} color={look().foreground} size={14} />}</If>
      {props.layer}
    </>
  );
  return (
    <If
      when={props.onPress}
      else={
        <View
          testID={props.testID}
          role="button"
          accessibilityLabel={props.accessibilityLabel ?? props.label}
          accessibilityState={{ disabled: props.disabled === true }}
          disabled={props.disabled}
          style={style()}
          hoverStyle={hover()}
        >
          {content()}
        </View>
      }
    >
      <BaseButton
        testID={props.testID}
        tooltip={props.tooltip}
        disabled={props.disabled}
        accessibilityLabel={props.accessibilityLabel ?? props.label}
        onPress={() => props.onPress?.()}
        style={style()}
        hoverStyle={hover()}
        focusVisibleStyle={focusRing()}
      >
        {content()}
      </BaseButton>
    </If>
  );
}

/** 组件要求缺失时的可见报错，对应 gpui-shell 的物化错误。 */
export function Broken(props: { ink: Accessor<Style>; message: string }) {
  console.error(`gpui: ${props.message}`);
  return <Label ink={props.ink} text={props.message} style={{ color: colors().destructive, fontSize: 12, lineHeight: 16 }} />;
}
