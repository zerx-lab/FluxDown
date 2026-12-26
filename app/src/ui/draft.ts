// 输入框里还没保存的内容由谁保管。在页面里跟着页面走：视图重建时保留，真正离开时提交一次。
import { cleanup, signal, untracked } from "nsh";
import { PageHostContext } from "./pageHost";

export interface FieldDraft<T> {
  /** `undefined` 表示没有改过。 */
  value(): T | undefined;
  set(value: T): void;
  /** 丢掉，不保存。 */
  discard(): void;
  /** 失焦、按回车时调用。 */
  commit(): void;
  /** 离开后才发现不能保存时调用：界面已经看不见，由外层提示是哪一项、为什么。 */
  tell(label: string, reason: string): void;
}

/**
 * 提交时先清空，再调 `save`；内容不合法就在 `save` 里 `set` 回去，输入留在框里。
 * `leaving` 为 true 时已经离开页面，`set` 没有效果。`key` 在一页内不重复。
 */
export type UseFieldDraft = <T>(key: string, save: (value: T, leaving: boolean) => void) => FieldDraft<T>;

/** 在组件体内调用。不在页面里时由组件自己保管，卸载时提交。 */
export const useFieldDraft: UseFieldDraft = (key, save) => (PageHostContext()?.useDraft ?? useOwnDraft)(key, save);

const useOwnDraft: UseFieldDraft = <T>(_key: string, save: (value: T, leaving: boolean) => void): FieldDraft<T> => {
  const typed = signal<T | undefined>(undefined);
  const submit = (leaving: boolean) => {
    const value = untracked(typed);
    if (value === undefined) return;
    typed.set(undefined);
    save(value, leaving);
  };
  cleanup(() => submit(true));
  return {
    value: () => typed(),
    set: (value) => typed.set(value),
    discard: () => typed.set(undefined),
    commit: () => submit(false),
    // 没有外层，也就没有地方可说。
    tell: () => {},
  };
};
