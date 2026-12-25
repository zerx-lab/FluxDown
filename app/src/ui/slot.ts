// 元素形式的 props 每读一次就新建一份视图。既要判断有没有、又要放进布局时，用它只取一次。
import type { JSX } from "nsh";
import { computed } from "nsh";

export interface Slot {
  /** 放进布局的内容；只放在一个地方。 */
  view: () => JSX.Element;
  /** 现在有没有内容；条件不成立的 `If`、每一部分都空的片段算没有。 */
  filled: () => boolean;
}

function isFilled(content: JSX.Element): boolean {
  if (typeof content === "function") return isFilled(content());
  if (Array.isArray(content)) return content.some(isFilled);
  return content !== undefined && content !== null && content !== false;
}

export function slot(read: () => JSX.Element | undefined): Slot {
  const view = computed<JSX.Element>(() => read());
  const filled = computed(() => isFilled(view()));
  return { view, filled };
}
