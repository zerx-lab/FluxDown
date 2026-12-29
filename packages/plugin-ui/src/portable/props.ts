// 节点属性读取。协议层已按 schema 校验，这里对缺失 / 类型不符的值一律退回默认，不让整棵树出错。
import type { ViewNode } from "../protocol";

export type Record_ = Readonly<Record<string, unknown>>;

export function str(source: Record_ | undefined, name: string): string {
  const value = source?.[name];
  return typeof value === "string" ? value : "";
}

/** 空串视为没给。 */
export function optStr(source: Record_ | undefined, name: string): string | undefined {
  return str(source, name) || undefined;
}

export function num(node: ViewNode, name: string): number | undefined {
  const value = node.p?.[name];
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

export function bool(node: ViewNode, name: string): boolean {
  return node.p?.[name] === true;
}

export function records(node: ViewNode, name: string): Record_[] {
  const value = node.p?.[name];
  if (!Array.isArray(value)) return [];
  return value.filter((item): item is Record_ => typeof item === "object" && item !== null && !Array.isArray(item));
}
