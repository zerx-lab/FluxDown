// 本组共用：参数校验、类型化子节点、保留状态、颜色与按键。
import { type Element, type Node, unwrap } from "../../element";
import { phase } from "../../scope";
import { params } from "../../theme";
import { theme as uiTheme, withAlpha } from "../../../ui";
import type { Method } from "../registry";

export const words = (en: string, cn: string): string => ((params.locale ?? "").startsWith("zh") ? cn : en);

export function boolean(value: unknown, api: string): boolean {
  if (typeof value !== "boolean") throw new TypeError(`${api} expects one boolean`);
  return value;
}

export function string(value: unknown, api: string): string {
  if (typeof value !== "string") throw new TypeError(`${api} expects one string`);
  return value;
}

export function nonEmpty(value: unknown, message: string): string {
  if (typeof value !== "string" || !value.trim()) throw new TypeError(message);
  return value;
}

export function oneOf<T extends string>(value: unknown, allowed: readonly T[], message: string): T {
  if (!allowed.includes(value as T)) throw new TypeError(message);
  return value as T;
}

export function whole(value: unknown, min: number, message: string): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value < min) throw new TypeError(message);
  return value;
}

export function callback<T>(value: unknown, message: string): T {
  if (typeof value !== "function") throw new TypeError(message);
  return value as T;
}

/** 记录一个经 `check` 校验的属性。 */
export const prop = (name: string, check: (value: unknown) => unknown): Method =>
  function (this: Element, value: unknown) {
    this.node.props[name] = check(value);
    return this;
  } as Method;

/** 无参数的模式方法，后调用的覆盖先前的。 */
export const mode = (name: string, value: unknown): Method =>
  function (this: Element) {
    this.node.props[name] = value;
    return this;
  } as Method;

const NEVER = ["disabled", "selected", "on_click", "role", "transition", "spring", "loop", "frames", "spin"];

/** 类型声明里为 `never` 的方法：与 gpui-shell 一样在调用处拒绝。 */
export function refuse(owner: string, ...allowed: string[]): Record<string, Method> {
  return Object.fromEntries(
    NEVER.filter((name) => !allowed.includes(name)).map((name) => [
      name,
      (() => {
        throw new TypeError(`${owner} does not declare \`${name}\``);
      }) as Method,
    ]),
  );
}

export const noChildren = (message: string): Method =>
  (() => {
    throw new TypeError(message);
  }) as Method;

export const partName = (node: Node): string | undefined =>
  node.kind.startsWith("component.") ? node.kind.slice("component.".length) : undefined;

/** 只承载数据、没有盒子的部件与根：gpui-shell 拒绝它们的样式。 */
export const carriesData = (name: string): string => `${name} carries data rather than a box, so it does not implement Styled`;

/** `child(value)`：只接受指定部件，报错与 gpui-shell 的 require_child 一致。 */
export function typed(parent: string, allowed: readonly string[], unstyled: readonly string[] = []): Method {
  return function (this: Element, value: unknown) {
    const node = unwrap(value);
    const name = node && partName(node);
    if (!name || !allowed.includes(name))
      throw new TypeError(`${parent} accepts only registered ${allowed.join(" or ")} children; received ${name ?? "an ordinary element"}`);
    if (unstyled.includes(name) && Object.keys(node.style).length) throw new TypeError(carriesData(name));
    // 原型链：组件类 → Element，取通用 `child`。
    return Object.getPrototypeOf(Object.getPrototypeOf(this)).child.call(this, value);
  } as Method;
}

/** 保留状态与 gpui-shell 一致：render / layout 阶段不能创建、修改或释放。 */
export function mutable(api: string): void {
  const now = phase();
  if (now === "render" || now === "layout") throw new TypeError(`${api}: retained component state cannot be updated during render or layout`);
}

export class RetainedState {
  private released = false;
  constructor(private readonly label: string) {
    mutable(`${label}.new(...)`);
  }
  protected live(): void {
    if (this.released) throw new TypeError(`this ${this.label} has been released`);
  }
  protected writable(method: string): void {
    this.live();
    mutable(`${this.label}.${method}`);
  }
  release(): boolean {
    mutable(`${this.label}.release()`);
    if (this.released) return false;
    this.released = true;
    return true;
  }
}

/** `State(...)` 与 `State.new(...)` 两种写法。 */
export const factory = <A extends unknown[], T>(make: (...args: A) => T) => Object.assign((...args: A) => make(...args), { new: make });

export function stateOf<T>(value: unknown, kind: abstract new (...args: never[]) => T, api: string): T {
  if (!(value instanceof kind)) throw new TypeError(`${api} expects a ${kind.name}`);
  return value as T;
}

export const focusRing = () => ({ boxShadow: `0 0 0 2px ${withAlpha(uiTheme().color.ring, 0.55)}` });

