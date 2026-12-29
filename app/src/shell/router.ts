// 导航入口。页面只用它，不接触导航栈。
import { batch } from "nsh";
import type { Route, Sheet, TabKey } from "./routes";
import { dismissSheet, presentSheet } from "./sheets";
import { activeTab, openRoute, paneEntries, popRoute, pushRoute, replaceRoute, showList } from "./stacks";

export const router = {
  /** 当前标签。 */
  tab: (): TabKey => activeTab(),

  /** 只切换标签，停在它离开时的那一页。 */
  setTab(tab: TabKey): void {
    activeTab.set(tab);
  },

  // 下面会去掉别的页的几个动作，遇到没保存的内容（`useUnsaved`）都先问，同意放弃后才执行。

  /** 让用户看到下载列表：切过去，并去掉盖住它的页。提示里的「查看」用它；`setTab` 在下载标签的二级页上没有反应。 */
  showDownloads(): void {
    showList("downloads");
  },

  /** 同上，看到的是订阅列表。 */
  showFeeds(): void {
    showList("rss");
  },

  /** 根页（列表）里打开二级页：手机推入，平板换掉右栏的内容（盖满窗口的页除外，见 `RouteOptions`）。给出 `tab` 时先切换过去。 */
  open(route: Route, tab?: TabKey): void {
    batch(() => {
      if (tab !== undefined) activeTab.set(tab);
      openRoute(route);
    });
  },

  /** 二级页里再进一层，返回时回到这一页。 */
  push(route: Route): void {
    pushRoute(route);
  },

  /**
   * 把打开着的 `from` 原位换成 `to`，不播放转场，它上下的页不动；每个标签都查，没有打开时什么也不做。
   * 用于内容换了编号，例如重新下载后的新任务。换上来的是新的一页，`usePageState` 从头开始。
   */
  replace(from: Route, to: Route): void {
    replaceRoute(from, to);
  },

  /** 去掉当前标签最上面的页，不询问。页面做完事情后关闭自己用 `useClosePage`。 */
  pop(): void {
    popRoute();
  },

  /** 当前标签里从根页打开的那一页；平板的列表据此标出选中行。在根页时为 null。 */
  detail: (): Route | null => paneEntries(activeTab())[1]?.route ?? null,

  /** 打开全局面板；已有面板时排在它后面。面板里的二级选择用自己的 `SelectSheet`，不走这里。 */
  present(sheet: Sheet): void {
    presentSheet(sheet);
  },

  /** 关闭正在显示的全局面板。 */
  dismiss(): void {
    dismissSheet();
  },
};
