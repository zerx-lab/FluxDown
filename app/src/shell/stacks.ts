// 每个标签一个导航栈。栈是各种排法共用的唯一状态：手机全部推入显示，
// 平板的第一项在左栏、其余在右栏；有侧栏时盖满窗口的页在最上层，因此窗口变化不丢页面。
import type { Signal } from "nsh";
import { batch, effect, signal, untracked } from "nsh";
import { createNavStack, type NavStackState } from "nsh/base";
import type { HostSession } from "../store/hostSession";
import { createScrollMemory, hasRail, isWide, type ScrollMemory } from "../ui";
import { createPageStore, leavePageStore, type PageStore } from "./pageStore";
import { isCoverRoute } from "./registry";
import { type Route, type RouteName, TABS, type TabKey } from "./routes";
import { createUnsaved, type Leavable, leaveThen } from "./unsaved";

/** 打开着的一页。页面视图可能因窗口宽窄变化重建，要留住的状态放在这里。 */
export interface StackEntry extends Leavable {
  readonly key: number;
  readonly tab: TabKey;
  /** null 是标签的根页。 */
  readonly route: Route | null;
  /** 进出都不播放转场：原位替换时换下的与换上的页，以及换主机后原地重建的页。 */
  readonly instant: Signal<boolean>;
  /** 页面的状态与没保存的输入。 */
  readonly store: PageStore;
  /** 同上，`HostScoped` 里属于这台主机的那一份；换主机后作废。 */
  hosted: { readonly session: HostSession; readonly store: PageStore } | null;
  /** 停在哪里。 */
  readonly scroll: ScrollMemory;
  /** 加一就回到顶部。 */
  readonly toTop: Signal<number>;
  /** 正在多选。 */
  readonly selecting: Signal<boolean>;
  /** 底部操作区的高度，没有时为 0。 */
  readonly footer: Signal<number>;
}

let nextKey = 0;

function createEntry(tab: TabKey, route: Route | null, instant = false): StackEntry {
  nextKey += 1;
  return {
    key: nextKey,
    tab,
    route,
    instant: signal(instant),
    store: createPageStore(),
    hosted: null,
    scroll: createScrollMemory(),
    toTop: signal(0),
    selecting: signal(false),
    footer: signal(0),
    unsaved: createUnsaved(),
  };
}

/** 宽屏时分成列表与详情两栏的标签；订阅始终是单栏。 */
const SPLIT: ReadonlySet<TabKey> = new Set(["downloads", "devices", "settings"]);

export const isSplit = (tab: TabKey): boolean => isWide() && SPLIT.has(tab);

export const activeTab = signal<TabKey>("downloads");

const stacks = Object.fromEntries(
  TABS.map((tab) => [tab, createNavStack<StackEntry>([createEntry(tab, null)])]),
) as Record<TabKey, NavStackState<StackEntry>>;

export const stackOf = (tab: TabKey): NavStackState<StackEntry> => stacks[tab];

// 移出导航栈才算离开这一页，不论由按钮、系统返回还是侧滑引起。
for (const tab of TABS) {
  let open: readonly StackEntry[] = [];
  effect(() => {
    const entries = stacks[tab].routes();
    const left = open.filter((entry) => !entries.includes(entry));
    open = entries;
    for (const { hosted, store, unsaved } of left) {
      // 已经保存或同意放弃；退场期间换主机不再提示。
      unsaved.set([]);
      if (hosted !== null) leavePageStore(hosted.store);
      leavePageStore(store);
    }
  });
}

/** 全部标签里打开着的页。 */
export const openEntries = (): readonly StackEntry[] => TABS.flatMap((tab) => stacks[tab].routes());

/** 标签的根页，始终在栈底。 */
export function rootOf(tab: TabKey): StackEntry {
  const root = stacks[tab].routes()[0];
  if (root === undefined) throw new Error(`empty stack: ${tab}`);
  return root;
}

export function topOf(tab: TabKey): StackEntry {
  return stacks[tab].routes().at(-1) ?? rootOf(tab);
}

/** 盖满窗口的页在栈里的位置，它上面的页也归它那一层；没有时是栈的长度。 */
function coverStart(entries: readonly StackEntry[]): number {
  const index = entries.findIndex(({ route }) => route !== null && isCoverRoute(route.name));
  return index === -1 ? entries.length : index;
}

/** 侧栏旁边的页；没有侧栏时是全部。 */
export function paneEntries(tab: TabKey): readonly StackEntry[] {
  const entries = stacks[tab].routes();
  return hasRail() ? entries.slice(0, coverStart(entries)) : entries;
}

/** 连侧栏一起盖住的那一层；没有侧栏时没有它，页都在导航栈里。 */
export function coverEntries(tab: TabKey): readonly StackEntry[] {
  const entries = stacks[tab].routes();
  return hasRail() ? entries.slice(coverStart(entries)) : [];
}

export const isCovered = (tab: TabKey): boolean => coverEntries(tab).length > 0;

/** 下载列表现在看得见：选中下载标签，且没有被盖住。双栏时右栏的页不算盖住。 */
export const downloadsVisible = (): boolean =>
  activeTab() === "downloads" &&
  (isSplit("downloads") ? !isCovered("downloads") : stacks.downloads.routes().length === 1);

/** 用户离开这一页；有没保存的内容先问。 */
export function leaveEntry(entry: StackEntry): void {
  leaveThen(
    () => [entry],
    () => stacks[entry.tab].remove(entry),
  );
}

/** 去掉 `entry` 上面的页；有没保存的内容先问。 */
function returnTo(entry: StackEntry): void {
  const stack = stacks[entry.tab];
  const above = () => {
    const index = stack.routes().indexOf(entry);
    return index === -1 ? [] : stack.routes().slice(index + 1);
  };
  leaveThen(above, () => {
    const count = above().length;
    if (count > 0) stack.pop(count);
  });
}

/** 切到下载列表，去掉盖住它的页；双栏时右栏照旧。 */
export function showDownloads(): void {
  untracked(() =>
    batch(() => {
      activeTab.set("downloads");
      const root = rootOf("downloads");
      returnTo(isSplit("downloads") ? (paneEntries("downloads").at(-1) ?? root) : root);
    }),
  );
}

/**
 * 从根页打开：双栏时换掉右栏的全部内容（有没保存的先问），否则推入。
 * 盖满窗口的页，以及它在上面时打开的页，都是推入。
 */
export function openRoute(route: Route): void {
  untracked(() => {
    const tab = activeTab();
    if (!isSplit(tab) || isCoverRoute(route.name) || isCovered(tab)) {
      pushRoute(route);
      return;
    }
    const [, detail, ...above] = stacks[tab].routes();
    if (above.length === 0 && detail?.route && sameRoute(detail.route, route)) return;
    leaveThen(
      () => stacks[tab].routes().slice(1),
      () => stacks[tab].setRoutes([rootOf(tab), createEntry(tab, route)]),
    );
  });
}

/** 推入一页。最上面已经是同一页时不重复推入（连点两下）；盖满窗口的页已经打开时回到它。 */
export function pushRoute(route: Route): void {
  untracked(() => {
    if (isCoverRoute(route.name) && returnToCover(route.name)) return;
    const tab = activeTab();
    const top = topOf(tab).route;
    if (top !== null && sameRoute(top, route)) return;
    stacks[tab].push(createEntry(tab, route));
  });
}

/** 切到这一页所在的标签，去掉它上面的页。没有打开时返回 false。 */
function returnToCover(name: RouteName): boolean {
  const cover = openEntries().find(({ route }) => route?.name === name);
  if (cover === undefined) return false;
  batch(() => {
    activeTab.set(cover.tab);
    returnTo(cover);
  });
  return true;
}

/** 把每个标签里与 `from` 相同的页原位换成 `to`，上下的页不动；没有打开时什么也不做。 */
export function replaceRoute(from: Route, to: Route): void {
  const matches = ({ route }: StackEntry) => route !== null && sameRoute(route, from);
  untracked(() =>
    batch(() => {
      for (const tab of TABS) {
        const entries = stacks[tab].routes();
        const replaced = entries.filter(matches);
        if (replaced.length === 0) continue;
        for (const entry of replaced) entry.instant.set(true);
        stacks[tab].setRoutes(entries.map((entry) => (replaced.includes(entry) ? createEntry(tab, to, true) : entry)));
      }
    }),
  );
}

export function popRoute(): void {
  untracked(() => {
    const stack = stacks[activeTab()];
    if (stack.routes().length > 1) stack.pop();
  });
}

/** 再点当前标签：单栏时先回到根页，已在根页（或双栏）时列表回到顶部。 */
export function reselectTab(): void {
  untracked(() => {
    const tab = activeTab();
    if (!isSplit(tab) && stacks[tab].routes().length > 1) {
      returnTo(rootOf(tab));
      return;
    }
    rootOf(tab).toTop.update((count) => count + 1);
  });
}

function sameRoute(a: Route, b: Route): boolean {
  const left: Record<string, unknown> = { ...a };
  const right: Record<string, unknown> = { ...b };
  const keys = new Set([...Object.keys(left), ...Object.keys(right)]);
  return [...keys].every((key) => left[key] === right[key]);
}
