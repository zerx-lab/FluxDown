// 一个标签的内容。手机与订阅是导航栈；宽屏的下载、设备、设置是左列表右详情。
// 有侧栏时盖满窗口的页在 `CoverPane`，由根视图放在侧栏之上。
// 几种排法读同一个栈，窗口宽窄变化时页面视图重建，页面状态留在 `StackEntry` 里。
// iOS 的左栏、右栏与盖满窗口的那一层各是一个系统导航栈；Android 没有双栏的系统导航，页面叠在一起由这里切换。
import type { JSX } from "nsh";
import { cleanup, computed, createAnimatedValue, effect, ErrorBoundary, platform, safeArea, untracked, View } from "nsh";
import { NavPage, NavStack } from "nsh/base";
import { t } from "../i18n";
import { duration, ease } from "../theme";
import { EmptyState, Page, type PageHost, PageHostContext, SplitPane } from "../ui";
import { useInputDraft } from "./inputDraft";
import { ColumnStack } from "./ios/ColumnStack";
import { PageScopeContext } from "./page";
import { routeComponent, tabEntry } from "./registry";
import { reportCrash } from "./report";
import type { TabKey } from "./routes";
import {
  activeTab,
  coverEntries,
  isCovered,
  isSplit,
  leaveEntry,
  paneEntries,
  rootOf,
  type StackEntry,
  stackOf,
  topOf,
} from "./stacks";
import { hasUnsaved } from "./unsaved";
import { appVisible } from "./visibility";

/** 每一栏都是系统导航栈。 */
const SYSTEM_COLUMNS = platform.os === "ios";

export function TabPane(props: { tab: TabKey }): JSX.Element {
  const tab = props.tab;
  const selected = () => activeTab() === tab;
  // 换到这个标签时淡入，不横移。iOS 的系统标签直接切换；整页半透明时玻璃也会失效，按钮要闪一下。
  const presence = createAnimatedValue(1);
  let shown = untracked(selected);
  effect(() => {
    const now = selected();
    if (now && !shown && !SYSTEM_COLUMNS) {
      presence.set(0);
      void ease(presence, 1, duration.fast);
    }
    shown = now;
  });
  // 只在有无之间变化时更新，否则右栏每推入一页都会重建，丢掉下面那页的输入。
  const hasDetail = computed(() => paneEntries(tab).length > 1);
  return (
    <View class="absolute inset-0" style={{ display: selected() ? "flex" : "none", opacity: presence }} testID={`tab-${tab}`}>
      <If
        when={isSplit(tab)}
        else={
          <NavStack state={stackOf(tab)} class="flex-1">
            {(entry) => (
              // 有侧栏时盖满窗口的那几页由 `CoverPane` 显示，栈里只留空位。
              <If when={coverEntries(tab).includes(entry)} else={<EntryView entry={entry} place="stack" />}>
                <NavPage title="" headerVisible={false} animation="none" />
              </If>
            )}
          </NavStack>
        }
      >
        <SplitPane
          list={SYSTEM_COLUMNS ? <Column tab={tab} entries={[rootOf(tab)]} place="list" /> : <EntryView entry={rootOf(tab)} place="list" />}
          detail={hasDetail() ? <Column tab={tab} entries={paneEntries(tab).slice(1)} place="detail" /> : undefined}
          placeholder={<EmptyState title={placeholder(tab)} />}
        />
      </If>
    </View>
  );
}

function placeholder(tab: TabKey): string {
  switch (tab) {
    case "devices":
      return t("appDetailEmptyDevices");
    case "settings":
      return t("appDetailEmptySettings");
    default:
      return t("appDetailEmptyDownloads");
  }
}

/** 连侧栏一起盖住的那一层；没有侧栏时什么都没有。 */
export function CoverPane(props: { tab: TabKey }): JSX.Element {
  const tab = props.tab;
  return (
    <If when={isCovered(tab)}>
      <View
        class="absolute inset-0 bg-background"
        style={{
          display: activeTab() === tab ? "flex" : "none",
          paddingLeft: safeArea().left,
          paddingRight: safeArea().right,
        }}
      >
        <Column tab={tab} entries={coverEntries(tab)} place="cover" />
      </View>
    </If>
  );
}

function Column(props: { tab: TabKey; entries: readonly StackEntry[]; place: "list" | "detail" | "cover" }): JSX.Element {
  if (!SYSTEM_COLUMNS) return <PageLayers entries={props.entries} place={props.place === "cover" ? "cover" : "detail"} />;
  return (
    <ColumnStack tab={props.tab} entries={props.entries}>
      {(entry) => <EntryView entry={entry} place={props.place} />}
    </ColumnStack>
  );
}

/** 叠在一起的页，只显示最上面的；被盖住的留着，返回时还在原处。 */
function PageLayers(props: { entries: readonly StackEntry[]; place: "detail" | "cover" }): JSX.Element {
  return (
    <View class="flex-1">
      <Each of={props.entries} key={(entry) => entry.key}>
        {(entry) => (
          <View class="absolute inset-0" style={{ display: props.entries.at(-1) === entry() ? "flex" : "none" }}>
            <FadeIn instant={entry().instant()}>
              <EntryView entry={entry()} place={props.place} />
            </FadeIn>
          </View>
        )}
      </Each>
    </View>
  );
}

function FadeIn(props: { instant: boolean; children: JSX.Element }): JSX.Element {
  const instant = untracked(() => props.instant);
  const presence = createAnimatedValue(instant ? 1 : 0);
  if (!instant) effect(() => void ease(presence, 1, duration.fast));
  return (
    <View class="flex-1" style={{ opacity: presence }}>
      {props.children}
    </View>
  );
}

function EntryView(props: { entry: StackEntry; place: "stack" | "list" | "detail" | "cover" }): JSX.Element {
  const { entry, place } = untracked(() => ({ entry: props.entry, place: props.place }));
  const { tab } = entry;
  const isRoot = entry.route === null;
  // 右栏换内容、盖满窗口的页打开时直接显示；在它们上面再推入的页照常转场。
  const isFirst = untracked(() => entry === (place === "cover" ? coverEntries(tab)[0] : place === "detail" ? paneEntries(tab)[1] : undefined));
  const onTop = () => (place === "list" ? !isCovered(tab) : topOf(tab) === entry);
  const active = computed(() => appVisible() && activeTab() === tab && onTop());
  // 同一个属性管进场与离场：换上来的页装好之后就恢复，离开时照常播放。
  effect(() => {
    if (!entry.instant()) return;
    const settled = setTimeout(() => entry.instant.set(false));
    cleanup(() => clearTimeout(settled));
  });
  const host: PageHost = {
    embedded: place !== "stack" && !SYSTEM_COLUMNS,
    column: place === "list" || place === "detail" ? place : null,
    instant: () => entry.instant() || isFirst,
    onBack: isRoot ? undefined : () => leaveEntry(entry),
    held: () => hasUnsaved(entry),
    // 左栏多选时，返回先退出多选。
    takesBack: () => active() && !(place === "detail" && rootOf(tab).selecting()),
    // 右栏的第一页由左栏切换，只有再往里的页面才有返回按钮。
    backButton: place === "detail" ? untracked(stackOf(tab).routes).indexOf(entry) > 1 : !isRoot,
    dock: place === "stack" && isRoot,
    active,
    scroll: entry.scroll,
    toTop: () => entry.toTop(),
    onSelecting: (selecting) => entry.selecting.set(selecting),
    onFooter: (height) => entry.footer.set(height),
    useDraft: useInputDraft,
  };
  const close = () => stackOf(tab).remove(entry);
  return (
    <PageScopeContext.Provider value={{ entry, store: entry.store, session: null, unsaved: entry.unsaved, close, active }}>
      <PageHostContext.Provider value={host}>
        <ErrorBoundary
          fallback={(error, reset) => {
            reportCrash(`page ${entry.route?.name ?? tab}`, error);
            return <BrokenPage root={isRoot} onRetry={reset} />;
          }}
        >
          <EntryContent entry={entry} />
        </ErrorBoundary>
      </PageHostContext.Provider>
    </PageScopeContext.Provider>
  );
}

function EntryContent(props: { entry: StackEntry }): JSX.Element {
  const { route, tab } = props.entry;
  if (route === null) {
    const Root = tabEntry(tab)?.page;
    return Root === undefined ? <MissingPage root /> : <Root />;
  }
  const Component = routeComponent(route.name);
  return Component === undefined ? <MissingPage /> : <Component params={route} />;
}

/** 没有登记的页面：说清楚，能返回。 */
function MissingPage(props: { root?: boolean }): JSX.Element {
  return (
    <Page title={t("appMissingTitle")} variant={props.root ? "root" : "pushed"}>
      <EmptyState icon="circle-question-mark" title={t("appMissingTitle")} message={t("appMissingMessage")} />
    </Page>
  );
}

function BrokenPage(props: { root: boolean; onRetry: () => void }): JSX.Element {
  return (
    <Page title={t("appBrokenTitle")} variant={props.root ? "root" : "pushed"}>
      <EmptyState
        icon="triangle-alert"
        title={t("appBrokenTitle")}
        message={t("appBrokenMessage")}
        actions={[{ label: t("mobileRetry"), icon: "refresh-cw", onPress: () => props.onRetry() }]}
      />
    </Page>
  );
}
