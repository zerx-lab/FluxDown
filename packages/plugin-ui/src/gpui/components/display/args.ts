// 本组共用：参数校验（报错对应 gpui-shell 的参数模式）、尺寸方法。
import type { Element } from "../../element";
import type { Method } from "../registry";

export function str(value: unknown, message: string): string {
  if (typeof value !== "string") throw new TypeError(message);
  return value;
}

/** 非空（去空白后）字符串。 */
export function filled(value: unknown, message: string): string {
  if (typeof value !== "string" || !value.trim()) throw new TypeError(message);
  return value;
}

export function bool(value: unknown, message: string): boolean {
  if (typeof value !== "boolean") throw new TypeError(message);
  return value;
}

export function finite(value: unknown, message: string, min = -3.4e38, max = 3.4e38): number {
  if (typeof value !== "number" || !(value >= min && value <= max)) throw new TypeError(message);
  return value;
}

export function integer(value: unknown, message: string, min = 0, max = Number.MAX_SAFE_INTEGER): number {
  if (!Number.isInteger(value) || (value as number) < min || (value as number) > max) throw new TypeError(message);
  return value as number;
}

export function oneOf<T extends string>(values: readonly T[], value: unknown, message: string): T {
  if (!values.includes(value as T)) throw new TypeError(`${message} expects ${values.join(", ")}; got ${JSON.stringify(value)}`);
  return value as T;
}

export const SIZES = ["xsmall", "small", "medium", "large"] as const;
export type Size = (typeof SIZES)[number];

/** 记录一个经 `parse` 校验的单参数属性。 */
export function set(prop: string, parse: (value: unknown) => unknown): Method {
  return function (this: Element, value?: unknown) {
    this.node.props[prop] = parse(value);
    return this;
  } as Method;
}

/** 无参数的开关方法。 */
export function flag(prop: string): Method {
  return function (this: Element) {
    this.node.props[prop] = true;
    return this;
  };
}

export const sizeMethod = (component: string): Method => set("size", (v) => oneOf(SIZES, v, `${component}.size`));

/** 源码拒绝子元素的组件：在挂载子元素时就抛错，而不是静默丢弃。 */
export function noChildren(message: string): Method {
  return function (this: Element) {
    throw new Error(message);
  };
}
