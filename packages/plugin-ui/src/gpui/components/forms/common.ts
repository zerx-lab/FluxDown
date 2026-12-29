// 表单组公用：状态对象基类、参数校验、图标与文字。
import { theme as uiTheme, withAlpha } from "../../../ui";
import { Element, type Listener, type Node, unwrap } from "../../element";
import { fluxdown } from "../../fluxdown";
import { bubble, call, emitTo, pointer, signatureOf } from "../../render/events";
import { phase } from "../../scope";
import { unknownMessage } from "../../style";
import type { ViewEntity } from "../../view";
import { componentSize, type ComponentSize } from "../button";
import type { Method } from "../registry";

/** 保留状态的公共部分：不能在 render 里创建或释放，释放后再用即抛错。 */
export class RetainedState<E extends string = never> {
  private released = false;
  private readonly listeners: Partial<Record<E, Listener[]>> = {};
  /** 渲染器挂载时记录，事件回调的 `cx.notify` 指向它。 */
  owner: ViewEntity | null = null;

  constructor(
    private readonly label: string,
    private readonly events: readonly E[],
  ) {
    if (phase() === "render") throw new TypeError(`${label}.new(...) is not allowed during render; create it in init or an event handler`);
  }

  protected live(): void {
    if (this.released) throw new TypeError(`this ${this.label} has been released`);
  }

  release(): boolean {
    if (phase() === "render") throw new TypeError(`${this.label}.release() is not allowed during render`);
    if (this.released) return false;
    this.released = true;
    for (const key of this.events) delete this.listeners[key];
    return true;
  }

  protected subscribe(event: E, handler: Listener, replace = false): boolean {
    this.live();
    if (!this.events.includes(event))
      throw new TypeError(`unknown ${this.label} event \`${String(event)}\`; expected one of: ${this.events.join(", ")}`);
    if (typeof handler !== "function") throw new TypeError("on(event, handler) expects a function");
    if (replace) this.listeners[event] = [handler];
    else (this.listeners[event] ??= []).push(handler);
    return true;
  }

  protected dispatch(event: E, payload: unknown): void {
    for (const handler of this.listeners[event] ?? []) emitTo(this.owner, `${this.label}.on("${event}")`, handler, payload);
  }
}

/**
 * 原语吞掉按下又不报告点击（验证码框、时间框）：左键抬起时把点击补给祖先，原生这两处不截断。
 * 按在祖先自己区域的点按由 NSH 直接交给祖先，签名相同只算一次。
 */
export function clickThrough(node: Node, e: Parameters<typeof pointer>[0] & { button: string | null }): void {
  if (e.button === "left" && node.parent) bubble(node.parent, "on_click", { click_count: 1, ...pointer(e, undefined) }, signatureOf(e));
}

export function stateOf<T>(value: unknown, kind: abstract new (...args: never[]) => T, api: string): T {
  if (!(value instanceof kind)) throw new TypeError(`${api} expects a ${kind.name}`);
  return value as T;
}

export function integer(value: unknown, api: string, min = 1): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value < min || value > 0xffff_ffff)
    throw new TypeError(`${api} expects ${min > 0 ? "a positive integer" : "a non-negative integer"}, got ${String(value)}`);
  return value;
}

export function string(value: unknown, api: string): string {
  if (typeof value !== "string") throw new TypeError(`${api} expects a string`);
  return value;
}

export function boolean(value: unknown, api: string): boolean {
  if (typeof value !== "boolean") throw new TypeError(`${api} expects one boolean`);
  return value;
}

/** 记录一个经 `check` 校验的参数。 */
export function prop(name: string, api: string, check: (value: unknown, api: string) => unknown): Method {
  return function (this: Element, value: unknown) {
    this.node.props[name] = check(value, api);
    return this;
  } as Method;
}

export const sizeMethod: Method = function (this: Element, value: unknown) {
  this.node.props.size = componentSize(value);
  return this;
} as Method;

/** gpui-shell 对组件未声明的 `disabled` / `selected` / `on_click` 一律拒绝。 */
export function refuse(...names: string[]): Record<string, Method> {
  return Object.fromEntries(
    names.map((name) => [
      name,
      (() => {
        throw new TypeError(unknownMessage(name));
      }) as Method,
    ]),
  );
}

/** 组件只接受指定种类的子元素。 */
export function onlyChildren(parent: string, kind: string): Record<string, Method> {
  return {
    child: function (this: Element, value: unknown) {
      const child = unwrap(value);
      if (child?.kind !== kind) throw new TypeError(`${parent} only accepts ${kind.slice(kind.indexOf(".") + 1)} children`);
      return Element.prototype.child.call(this, value);
    } as Method,
  };
}

export const sizeOf = (node: Node): ComponentSize => (node.props.size as ComponentSize | undefined) ?? "medium";

export const flag = (node: Node, name: string): boolean => node.props[name] === true;
export const textProp = (node: Node, name: string): string | undefined => node.props[name] as string | undefined;

/** 读屏名称：显式标签优先，其次可见文字与提示。 */
export const accessibleName = (node: Node): string | undefined =>
  textProp(node, "accessibility_label") ?? textProp(node, "label") ?? textProp(node, "tooltip");

export function change(node: Node, value: unknown, name = "on_change"): void {
  const handler = node.on[name];
  if (handler) call(node, name, handler, value);
}

export const focusRing = () => ({ boxShadow: `0 0 0 2px ${withAlpha(uiTheme().color.ring, 0.55)}` });

/** 控件自带的少量文案，跟随宿主 locale。 */
const WORDS = {
  increase: ["Increase", "增加"],
  decrease: ["Decrease", "减少"],
  clear: ["Clear", "清除"],
  pickDate: ["Select date", "选择日期"],
  pickColor: ["Pick a color", "选择颜色"],
  hex: ["Hex color", "十六进制颜色"],
  previous: ["Previous month", "上一月"],
  next: ["Next month", "下一月"],
  time: ["Time", "时间"],
} as const;
export const word = (key: keyof typeof WORDS): string => WORDS[key][fluxdown.locale().startsWith("zh") ? 1 : 0];

export const star = (index: number, max: number): string =>
  fluxdown.locale().startsWith("zh") ? `${max} 星中的第 ${index} 星` : `Star ${index} of ${max}`;

const HEAD =
  '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">';
const svg = (body: string, head = HEAD): string => `data:image/svg+xml,${encodeURIComponent(`${head}${body}</svg>`)}`;
const STAR = '<path d="M11.525 2.295a.53.53 0 0 1 .95 0l2.31 4.679a2 2 0 0 0 1.595 1.16l5.166.756a.53.53 0 0 1 .294.904l-3.736 3.638a2 2 0 0 0-.611 1.878l.882 5.14a.53.53 0 0 1-.771.56l-4.618-2.428a2 2 0 0 0-1.973 0L6.396 21.01a.53.53 0 0 1-.77-.56l.881-5.139a2 2 0 0 0-.611-1.879L2.16 9.795a.53.53 0 0 1 .294-.906l5.165-.755a2 2 0 0 0 1.597-1.16z"/>';

export const GLYPHS = {
  check: svg('<path d="M20 6 9 17l-5-5"/>'),
  minus: svg('<path d="M5 12h14"/>'),
  plus: svg('<path d="M5 12h14M12 5v14"/>'),
  star: svg(STAR),
  starFill: svg(STAR, HEAD.replace('fill="none"', 'fill="#000"')),
  chevronLeft: svg('<path d="m15 18-6-6 6-6"/>'),
  chevronRight: svg('<path d="m9 18 6-6-6-6"/>'),
  calendar: svg('<path d="M8 2v4M16 2v4M3 10h18"/><rect width="18" height="18" x="3" y="4" rx="2"/>'),
};
