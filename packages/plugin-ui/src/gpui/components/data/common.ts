// data 组共用：参数校验、保留状态、类型化子元素与着色。
import { Element, type Node, unwrap } from "../../element";
import { phase } from "../../scope";
import { splitStyle } from "../../render/text";
import type { Style } from "../../style";
import type { DrawProps, Method } from "../registry";

export function refuseInRender(api: string): void {
  const now = phase();
  if (now === "render" || now === "layout")
    throw new TypeError(`${api} cannot run during render; create state in init() or in an event handler and keep it on the view`);
}

export function refuseEditInRender(api: string): void {
  const now = phase();
  if (now === "render" || now === "layout")
    throw new TypeError(`${api} cannot run during render or layout; mutate state from an event handler or task`);
}

/** `cx.new` 之外的保留状态：渲染期不可建、不可释放，释放后使用即抛错。 */
export class Retained {
  private released = false;
  constructor(private readonly typeName: string) {
    refuseInRender(`${typeName}.new`);
  }
  release(): boolean {
    refuseEditInRender(`${this.typeName}.release()`);
    if (this.released) return false;
    this.released = true;
    return true;
  }
  alive(): void {
    if (this.released) throw new Error(`this ${this.typeName} was released`);
  }
}

export function stateOf<T extends Retained>(value: unknown, Class: new (...args: never[]) => T, api: string, name: string): T {
  if (!(value instanceof Class)) throw new TypeError(`${api} expects a ${name}`);
  value.alive();
  return value;
}

export function nonEmpty(value: unknown, message: string): string {
  if (typeof value === "number") return String(value);
  if (typeof value !== "string" || value.trim() === "") throw new TypeError(message);
  return value;
}

export function num(value: unknown, message: string, min: number, integer = false): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value < min || (integer && !Number.isInteger(value)))
    throw new TypeError(message);
  return value;
}

export function bool(value: unknown, api: string): boolean {
  if (typeof value !== "boolean") throw new TypeError(`${api} expects a boolean`);
  return value;
}

/** 记录布尔属性；源码里这些方法必须带参数。 */
export function flag(name: string, api: string): Method {
  return function (value?: unknown) {
    this.node.props[name] = bool(value, api);
    return this;
  } as Method;
}

/** 组件未声明的行为方法：运行时拒绝。 */
export function refused(component: string, names: readonly string[]): Record<string, Method> {
  return Object.fromEntries(
    names.map((name) => [
      name,
      (() => {
        throw new TypeError(`${component} does not declare \`${name}\``);
      }) as Method,
    ]),
  );
}

export const UNDECLARED = ["disabled", "selected", "on_click", "role", "transition", "spring", "loop", "frames", "spin"] as const;

const label = (node: Node | undefined): string => (node && node.kind.startsWith("component.") ? node.kind.slice("component.".length) : "an ordinary element");

/** 只接受指定组件做子元素（`parent accepts only registered X children`）。 */
export function typedChild(parent: string, allowed: readonly string[]): Method {
  return function (value: unknown) {
    const node = unwrap(value);
    if (!node || !allowed.includes(label(node)))
      throw new TypeError(`${parent} accepts only registered ${allowed.join(" or ")} children; received ${label(node)}`);
    return Element.prototype.child.call(this, value);
  } as Method;
}

/** 向上找最近的某种节点。 */
export function ancestor(node: Node, kind: string): Node | undefined {
  for (let at = node.parent; at; at = at.parent) if (at.kind === kind) return at;
  return undefined;
}

/** 组件默认文字样式：继承值 < 默认值 < 节点自己声明的值。 */
export const inkWith = (props: DrawProps, defaults: () => Style) => (): Style => ({
  ...props.ink(),
  ...defaults(),
  ...splitStyle(props.node().style).text,
});
