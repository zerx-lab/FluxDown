// 页面从壳层取用的能力，都在组件体内调用。
import type { Accessor, Signal } from "nsh";
import { batch, computed, context, signal, untracked } from "nsh";
import type { HostSession } from "../store/hostSession";
import type { PageStore } from "./pageStore";
import type { StackEntry } from "./stacks";
import type { Leavable } from "./unsaved";
import { appVisible } from "./visibility";

export interface PageScope {
  /** 所在的页；面板里没有。 */
  entry: StackEntry | null;
  /** 状态与草稿放在哪里：页面自己的，或 `HostScoped` 里属于那台主机的。不随主机走的面板没有。 */
  store: PageStore | null;
  /** 内容属于哪台主机；不随主机走的没有。 */
  session: HostSession | null;
  /** 没保存的内容登记在哪里：所在的页或面板。 */
  unsaved: Leavable["unsaved"] | null;
  /** 去掉所在的页，不询问；面板里没有。 */
  close: (() => void) | null;
  active: Accessor<boolean>;
}

export const PageScopeContext = context<PageScope>({
  entry: null,
  store: null,
  session: null,
  unsaved: null,
  close: null,
  active: appVisible,
});

function pageStore(caller: string): PageStore {
  const { store } = PageScopeContext();
  if (store === null) throw new Error(`${caller} 只能在标签页、二级页或随主机走的面板里使用`);
  return store;
}

/**
 * 窗口宽窄变化、页面视图重建时也要留住的状态：选中项、筛选条件、正在填的表单。离开这一页后清除；
 * 在 `HostScoped` 里，换主机后也从头来。`key` 在一页内不重复。滚动位置由 `Page` 保留，不用自己存。
 */
export function usePageState<T>(key: string, initial: () => T): Signal<T> {
  const { state } = pageStore("usePageState");
  const saved = state.get(key) as Signal<T> | undefined;
  if (saved !== undefined) return saved;
  const created = signal(initial());
  state.set(key, created as Signal<unknown>);
  return created;
}

export interface PageDraft<T> {
  /** `undefined` 表示没有改过。 */
  value(): T | undefined;
  set(value: T): void;
  /** 丢掉，不保存。 */
  discard(): void;
  /** 失焦、按回车时调用。 */
  commit(): void;
}

/**
 * 还没保存的输入。转屏、输入框被收起时保留；真正离开页面（返回、关闭、换主机）时自动提交一次。
 * 提交时先清空，再调 `save`：内容不合法就在 `save` 里 `set` 回去，输入留在框里；离开时 `set` 没有效果。
 * `leaving` 为 true 时界面已经看不见，没保存的原因要用提示条说。`key` 在一页内不重复。
 */
export function usePageDraft<T>(key: string, save: (value: T, leaving: boolean) => void): PageDraft<T> {
  const store = pageStore("usePageDraft");
  const typed = usePageState<T | undefined>(`draft:${key}`, () => undefined);
  const submit = (leaving: boolean) => {
    const value = untracked(typed);
    if (value === undefined) return;
    batch(() => {
      typed.set(undefined);
      save(value, leaving);
    });
  };
  // 视图重建后换成新视图的 `save`；视图先撤下、之后才离开的，用最后一个。
  store.drafts.set(key, () => submit(true));
  return {
    value: () => typed(),
    set: (value) => {
      if (!store.left) typed.set(value);
    },
    discard: () => typed.set(undefined),
    commit: () => submit(false),
  };
}

/** 真正离开页面时调用一次，在草稿提交之后；时机同 `usePageDraft`。`key` 在一页内不重复。 */
export function usePageLeave(key: string, run: () => void): void {
  pageStore("usePageLeave").leaving.set(key, run);
}

/**
 * 关闭本页自己：保存、删除完成后用它，不再询问。不管这一页现在是不是在最上面、在哪个标签里，都只去掉它。
 * 用户已经离开，或页面已换成另一台主机的内容时，什么也不做。
 */
export function useClosePage(): () => void {
  const store = pageStore("useClosePage");
  const { close } = PageScopeContext();
  if (close === null) throw new Error("useClosePage 只能在标签页或二级页里使用");
  return () => {
    if (!store.left) close();
  };
}

/** 这一页正在显示：应用可见、标签选中、没有被二级页盖住。 */
export function usePageActive(): Accessor<boolean> {
  return PageScopeContext().active;
}

/** 只在页面显示时跟随数据的派生值；离开后停在最后的结果，回来时重算。排序、筛选、合计都用它。 */
export function activeComputed<T>(read: () => T): Accessor<T> {
  const active = usePageActive();
  let last: { value: T } | null = null;
  return computed<T>(() => {
    if (active() || last === null) last = { value: read() };
    return last.value;
  });
}
