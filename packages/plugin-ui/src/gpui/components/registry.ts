// 组件家族注册接口。一个家族一个文件 `components/<family>.tsx`：构造器、专有方法、状态类型、绘制组件。
import type { Accessor, ViewStyle } from "nsh";
import type { JSX } from "nsh";
import { blank, Element, type Node } from "../element";
import type { Style } from "../style";

export type ModuleName = "gpui-kit" | "gpui-base" | "gpui-component" | "gpui-shell" | "gpui-fps" | "fluxdown";

/** 绘制组件的属性。全部是访问器或 getter：在绑定里读取即原地更新，组件函数只执行一次。 */
export interface DrawProps {
  /** 当前节点。重绘时换成同一位置的新节点，组件实例与原生状态保留。 */
  node: Accessor<Node>;
  /** 祖先继承下来、并叠加了本节点自身声明的文字样式。 */
  ink: Accessor<Style>;
  /** 外层盒子的样式与事件：节点样式、状态样式、事件、焦点、动画、a11y。展开到组件根元素上。 */
  frame: Frame;
}

/** 根元素要展开的属性。 */
export interface Frame {
  /** 节点样式（含动画与按下 / 悬停状态），不含文字样式。 */
  readonly style: ViewStyle;
  readonly hoverStyle: ViewStyle | undefined;
  readonly activeStyle: ViewStyle | undefined;
  readonly focusStyle: ViewStyle | undefined;
  readonly testID: string | undefined;
  readonly tooltip: JSX.Element | undefined;
  /** 事件与焦点属性；组件根元素支持的话整个展开。 */
  readonly events: Record<string, unknown>;
}

export type Draw = (props: DrawProps) => JSX.Element;

export type Method = (this: Element, ...args: never[]) => Element;

export interface ComponentSpec {
  draw: Draw;
  /** 覆盖或新增元素方法；同名时优先于通用样式方法。 */
  methods?: Record<string, Method>;
}

const draws = new Map<string, Draw>();
/** 家族导出，按模块名分组。 */
export const modules: Record<ModuleName, Record<string, unknown>> = {
  "gpui-kit": {},
  "gpui-base": {},
  "gpui-component": {},
  "gpui-shell": {},
  "gpui-fps": {},
  fluxdown: {},
};

export function provide(module: ModuleName, values: Record<string, unknown>): void {
  if (module !== "gpui-component") Object.assign(modules[module], values);
  else for (const [name, value] of Object.entries(values)) modules[module][name] = callable(value);
}

/**
 * gpui-component 带 `new` 的构造器支持 `X(...)`、`new X(...)`、`X.new(...)` 三种写法
 * （源码 `push_new_alias`）；gpui-base 只有 `X.new`。
 */
function callable(value: unknown): unknown {
  const make = (value as { new?: unknown } | undefined)?.new;
  if (typeof make !== "function") return value;
  // 必须是 `function`：箭头函数不能 `new`；构造器返回对象时 `new` 得到的就是它。
  const constructor = function (...args: unknown[]): unknown {
    return make(...args);
  };
  return Object.assign(constructor, value, { new: constructor });
}

export const drawOf = (kind: string): Draw | undefined => draws.get(kind);

/** 登记一种节点；返回构造这种元素的函数。`kind` 形如 `component.Button`，全局唯一。 */
export function component(kind: string, spec: ComponentSpec): (key?: string | null) => Element {
  if (draws.has(kind)) throw new Error(`component \`${kind}\` is already registered`);
  draws.set(kind, spec.draw);
  class Component extends Element {}
  Object.assign(Component.prototype, spec.methods);
  return (key = null) => new Component(blank(kind, key));
}

/** 构造器参数里的元素标识。 */
export function elementId(value: unknown): string {
  if (typeof value === "number" || typeof value === "string") {
    const id = String(value);
    if (id) return id;
  }
  throw new TypeError("a component needs a non-empty string id");
}

/** 记录一个属性值的方法；`this.node.props[name] = value`。 */
export function record(name: string, fallback: unknown = true): Method {
  return function (value?: unknown) {
    this.node.props[name] = value === undefined ? fallback : value;
    return this;
  } as Method;
}

/** 把事件处理器记到 `node.on[name]` 的方法。 */
export function listen(name: string): Method {
  return function (handler: unknown) {
    if (typeof handler !== "function") throw new TypeError(`${name}(handler) expects a function`);
    this.node.on[name] = handler as Element["node"]["on"][string];
    return this;
  } as Method;
}
