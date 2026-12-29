// 测试用节点构造。
import type { ViewNode } from "../../src/protocol";

export const node = (id: string, k: string, p: Record<string, unknown> = {}, c?: ViewNode[]): ViewNode => ({
  id,
  k,
  p,
  ...(c ? { c } : {}),
});

export const column = (children: ViewNode[], p: Record<string, unknown> = {}): ViewNode =>
  node("root", "stack", p, children);

export const IMAGE_ID = "12345678-1234-1234-1234-123456789abc";
