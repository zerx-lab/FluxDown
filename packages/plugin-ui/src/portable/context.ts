import { type Accessor, context } from "nsh";
import type { PortableBridge } from "./bridge";
import type { PortableSession } from "./session";

export interface PortableContext {
  session: PortableSession;
  bridge: PortableBridge;
  /** 根节点是可增长的纵向 stack：滚动区与增长容器吃满剩余高度。 */
  fill: Accessor<boolean>;
  /** 没有文字标签的控件给读屏器的名称。 */
  label: (key: "input" | "select" | "progress" | "loading" | "tabs" | "table" | "list") => string;
}

export const Portable = context<PortableContext | null>(null);

export function usePortable(): PortableContext {
  const value = Portable();
  if (!value) throw new Error("可移植节点必须渲染在 PortableApp 里");
  return value;
}
