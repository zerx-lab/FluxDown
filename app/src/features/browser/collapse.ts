// 手机上工具栏随网页滚动收起与出现。网页只在收起之前、出现之后各排版一次，动画过程中尺寸不变。
import { cleanup, signal, untracked } from "nsh";
import { duration } from "../../theme";
import type { PageEvents } from "./component";

export interface Collapse {
  /** 工具栏收起了，或正在收起。 */
  readonly hidden: () => boolean;
  /** 网页可以占用工具栏的位置。 */
  readonly vacated: () => boolean;
  readonly scrolled: (event: PageEvents["scroll"]) => void;
  readonly show: () => void;
}

/** 在组件体内调用。 */
export function useCollapse(): Collapse {
  const hidden = signal(false);
  const vacated = signal(false);
  // 到底时工具栏出现，网页变矮，又能往下滚一小段；往上滚过之后才再次收起，免得来回跳。
  let atEnd = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  cleanup(() => clearTimeout(timer));

  const set = (next: boolean) => {
    if (untracked(hidden) === next) return;
    hidden.set(next);
    clearTimeout(timer);
    if (next) vacated.set(true);
    else timer = setTimeout(() => vacated.set(false), duration.base);
  };

  return {
    hidden,
    vacated,
    scrolled: ({ direction }) => {
      if (direction === "down") {
        if (!atEnd) set(true);
        return;
      }
      atEnd = direction === "end";
      set(false);
    },
    show: () => {
      atEnd = false;
      set(false);
    },
  };
}
