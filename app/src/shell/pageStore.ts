// 一页里比视图活得久的部分。窗口宽窄变化时视图重建，它原样留着；真正离开时提交没保存的输入，然后作废。
import type { Signal } from "nsh";
import { batch, untracked } from "nsh";
import { reportCrash } from "./report";

export interface PageStore {
  /** `usePageState` 的值。 */
  readonly state: Map<string, Signal<unknown>>;
  /** 提交还没保存的输入。 */
  readonly drafts: Map<string, () => void>;
  /** 草稿提交之后的收尾。 */
  readonly leaving: Map<string, () => void>;
  /** 已经离开；退场动画期间视图还在，但改动不再有去处。 */
  left: boolean;
}

export const createPageStore = (): PageStore => ({
  state: new Map(),
  drafts: new Map(),
  leaving: new Map(),
  left: false,
});

export function leavePageStore(store: PageStore): void {
  if (store.left) return;
  store.left = true;
  untracked(() =>
    batch(() => {
      for (const [key, run] of [...store.drafts, ...store.leaving]) {
        try {
          run();
        } catch (error) {
          // 一项出错不能连累其余的输入。
          reportCrash(`leaving page (${key})`, error);
        }
      }
    }),
  );
}
