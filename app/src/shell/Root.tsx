// 根视图：导航、四个标签、全局面板与提示。
import type { JSX } from "nsh";
import { computed, effect, View } from "nsh";
import { BackHandler } from "nsh/mobile";
import { fmt, t } from "../i18n";
import { transfers } from "../store";
import { type ActionItem, Dock, hasRail, type IconName, type NavItem, type NavProgress, SideRail, type SideRailProps } from "../ui";
import { newTaskSources, tabEntry } from "./registry";
import { router } from "./router";
import { TABS, type TabKey } from "./routes";
import { SheetHost } from "./SheetHost";
import { activeTab, isCovered, reselectTab, rootOf, topOf } from "./stacks";
import { CoverPane, TabPane } from "./TabPane";
import { toast } from "./toast";
import { ToastHost } from "./ToastHost";

const ICONS: Record<TabKey, IconName> = {
  downloads: "download",
  rss: "rss",
  devices: "monitor-smartphone",
  settings: "settings",
};

/** 应用没有从右到左的语言，组件用固定的左右边距：手机是阿拉伯语等语言时也不镜像。 */
const LEFT_TO_RIGHT = { direction: "ltr" } as const;

export function Root(): JSX.Element {
  // 第一次打开时才装载，之后一直留着。
  const opened = computed<readonly TabKey[]>((previous = []) => {
    const tab = activeTab();
    return previous.includes(tab) ? previous : [...previous, tab];
  });
  // 二级页与多选时底部栏离场（DESIGN §3.1）。
  const pushed = () => topOf(activeTab()) !== rootOf(activeTab());
  const selecting = () => rootOf(activeTab()).selecting();
  // 安卓的惯例：别的标签退到底后先回到下载，再退出应用。下载页不登记，系统照常预览返回桌面。
  effect(() => {
    if (activeTab() === "downloads" || pushed() || selecting()) return;
    BackHandler.on("press", () => {
      router.setTab("downloads");
      return true;
    });
  });
  return (
    <View class="flex-1 bg-background" style={LEFT_TO_RIGHT}>
      {/* 被盖满窗口的页挡住时不画、不朗读，但保留布局，关掉后原样回来。 */}
      <View class="flex-1 flex-row" style={{ visibility: isCovered(activeTab()) ? "hidden" : "visible" }}>
        <If when={hasRail()}>
          <SideRail {...navigation} />
        </If>
        <View class="min-w-0 flex-1">
          <Each of={opened()}>{(tab) => <TabPane tab={tab()} />}</Each>
          <If when={!hasRail()}>
            <Dock {...navigation} visible={!selecting()} pushed={pushed()} />
          </If>
        </View>
      </View>
      <Each of={opened()}>{(tab) => <CoverPane tab={tab()} />}</Each>
      <ToastHost aboveDock={!hasRail() && !pushed() && !selecting()} />
      <SheetHost />
    </View>
  );
}

/** 外部唤起的确认窗：背景透明，只有新建下载。 */
export function CaptureRoot(): JSX.Element {
  return (
    <View class="flex-1" style={LEFT_TO_RIGHT}>
      <SheetHost />
    </View>
  );
}

/** 当前页登记的新建动作；没有登记时是新建下载。 */
const creation = () => tabEntry(activeTab())?.create;

const navigation: SideRailProps = {
  get items() {
    return TABS.map((tab): NavItem => ({ key: tab, label: tabLabel(tab), icon: ICONS[tab], badge: tabEntry(tab)?.badge?.() }));
  },
  get selected() {
    return activeTab();
  },
  onSelect(key) {
    const tab = TABS.find((candidate) => candidate === key);
    if (tab === undefined) return;
    if (tab === router.tab()) reselectTab();
    else router.setTab(tab);
  },
  get newLabel() {
    return creation()?.title() ?? t("newDownload");
  },
  onNew() {
    const create = creation();
    if (create === undefined) return router.present({ name: "newTask" });
    const reason = create.available?.() ?? null;
    if (reason === null) void create.run();
    else toast.show({ text: reason });
  },
  get newMenu() {
    return creation() === undefined ? newTaskMenu() : [];
  },
  get progress() {
    return overallProgress();
  },
  get accessibilityLabel() {
    return t("appNavLabel");
  },
};

function tabLabel(tab: TabKey): string {
  switch (tab) {
    case "downloads":
      return t("mobileNavDownloads");
    case "rss":
      return t("mobileNavRss");
    case "devices":
      return t("mobileNavDevices");
    case "settings":
      return t("mobileNavSettings");
  }
}

function newTaskMenu(): ActionItem[] {
  return [
    {
      id: "paste",
      label: t("appPasteAndDownload"),
      icon: "clipboard-paste",
      onSelect: () => router.present({ name: "newTask", paste: true }),
    },
    ...newTaskSources().map((source) => ({
      id: source.id,
      label: source.label(),
      icon: source.icon,
      onSelect: () => router.present({ name: "newTask", source: source.id }),
    })),
  ];
}

/** 回到下载页，露出最上面的传输面板。 */
function showTransfers(): void {
  router.showDownloads();
  rootOf("downloads").toTop.update((count) => count + 1);
}

/** 有传输且不在下载页时的总进度；下载页自己有传输面板。 */
function overallProgress(): NavProgress | null {
  if (activeTab() === "downloads") return null;
  const { count, downloadBps, downloadedBytes, totalBytes } = transfers();
  if (count === 0) return null;
  const speed = fmt.speed(downloadBps);
  return {
    key: "downloads",
    value: totalBytes ? Math.min(1, downloadedBytes / totalBytes) : null,
    text: `${t("appPanelCount", { n: count })} · ${speed}`,
    label: t("appNavTransfers", { n: count, speed }),
    onPress: showTransfers,
  };
}
