// 属于某台主机的界面。切换在后台完成，用户可能正开着旧主机的页面：
// 页面按主机重建，面板关闭，没保存的输入仍交给原来那台主机。
import type { JSX } from "nsh";
import { cleanup, computed, context, effect, untracked } from "nsh";
import { hosts, session, type TargetSession } from "../store";
import type { HostSession } from "../store/hostSession";
import { PageHostContext, resetScroll } from "../ui";
import { hostProblem, HostUnreached } from "./HostBanner";
import { type PageScope, PageScopeContext } from "./page";
import { createPageStore, leavePageStore, type PageStore } from "./pageStore";
import { TABS } from "./routes";
import { type StackEntry, stackOf } from "./stacks";

/** 页面所属的主机。换主机后页面会重建，所以它在组件存续期间不变。 */
export interface PageHost extends Pick<TargetSession, "hostId" | "data" | "rpc" | "settings"> {
  /** 主机名称，用在提示里。 */
  name(): string;
}

export const PageHostScope = context<PageHost | null>(null);

/** 在 `HostScoped` 里，或登记时写了 `hostScoped` 的面板里，在组件体内调用。 */
export function usePageHost(): PageHost {
  const host = PageHostScope();
  if (host === null) throw new Error("usePageHost 只能在 HostScoped 或随主机走的面板里使用");
  return host;
}

// 换主机就是离开旧主机的页面，不论它的视图此刻在不在。会话随后才关闭，关闭前会发完等待中的设置改动。
effect(() => {
  const current = session.current();
  untracked(() => {
    for (const tab of TABS) for (const entry of stackOf(tab).routes()) storeOf(entry, current);
  });
});

/** 这一页里属于这台主机的状态；还留着别的主机的，先离开它。 */
function storeOf(entry: StackEntry, current: HostSession): PageStore | null {
  if (entry.hosted !== null && entry.hosted.session !== current) {
    const { store } = entry.hosted;
    entry.hosted = null;
    // 还是这一页，不当作推入新的一页。
    entry.instant.set(true);
    resetScroll(entry.scroll);
    leavePageStore(store);
  }
  return entry.hosted?.store ?? null;
}

/**
 * 按主机重建内容：换主机后页面、面板、草稿与 `usePageState` 都从头来；转屏不受影响。
 * 从没连上过、现在又连不上时，里面的二级页写明原因与办法，不停在骨架上；根页由 `HostBanner` 说明。
 */
export function HostScoped(props: { children: () => JSX.Element }): JSX.Element {
  const page = PageScopeContext();
  return (
    <Each of={[session.current()]} key={(current) => current}>
      {(current) => <HostPage page={page} session={current()} content={props.children} />}
    </Each>
  );
}

function HostPage(props: { page: PageScope; session: HostSession; content: () => JSX.Element }): JSX.Element {
  const { page, current, content } = untracked(() => ({
    page: props.page,
    current: props.session,
    content: props.content,
  }));
  const { entry } = page;
  let store = entry === null ? null : storeOf(entry, current);
  if (store === null) {
    store = createPageStore();
    if (entry === null) cleanup(leaving(store));
    else entry.hosted = { session: current, store };
  }
  const outer = PageHostContext();
  const unreached = computed(() => current.data.hello() === null && hostProblem() !== null);
  const pageHost =
    outer === null || entry === null || entry.route === null
      ? outer
      : { ...outer, instead: () => (unreached() ? <HostUnreached /> : undefined) };
  return (
    <PageHostContext.Provider value={pageHost}>
      <Scoped scope={{ ...page, store, session: current }} session={current} content={content} />
    </PageHostContext.Provider>
  );
}

/** 随主机走的面板：属于打开时的主机，不重建；换主机由 `SheetHost` 关闭，退场期间内容不变。 */
export function HostSheet(props: { session: HostSession; content: () => JSX.Element }): JSX.Element {
  const own = untracked(() => props.session);
  const store = createPageStore();
  const leave = leaving(store);
  // 换主机时立刻提交没保存的输入：退场动画结束时旧会话已经关闭。
  effect(() => {
    if (session.current() !== own) leave();
  });
  cleanup(leave);
  return <Scoped scope={{ ...PageScopeContext(), store, session: own }} session={own} content={props.content} />;
}

const leaving = (store: PageStore) => () => leavePageStore(store);

function Scoped(props: { scope: PageScope; session: HostSession; content: () => JSX.Element }): JSX.Element {
  const { hostId, data, rpc, settings } = untracked(() => props.session);
  const host: PageHost = { hostId, data, rpc, settings, name: () => hosts.name(hostId) };
  return (
    <PageScopeContext.Provider value={props.scope}>
      <PageHostScope.Provider value={host}>
        <Content of={props.content} />
      </PageHostScope.Provider>
    </PageScopeContext.Provider>
  );
}

/** 放进组件体里执行，内容里读到的信号不会让整页重建。 */
function Content(props: { of: () => JSX.Element }): JSX.Element {
  return untracked(() => props.of)();
}
