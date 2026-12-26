// 一个标签页的网页，以及它的事件去哪里。
import type { JSX } from "nsh";
import { cleanup, untracked } from "nsh";
import { usePageActive } from "../../shell";
import { glassFloating } from "../../ui";
import { type PageEvents, WebPage } from "./component";
import { askExternal, receiveDownload, receiveResources, showPressMenu } from "./media";
import { attachPage, type BrowserTab, failed, navigated, openTab, pageClosed, send } from "./tabs";

export interface TabViewProps {
  tab: BrowserTab;
  /** 正在看的标签页。 */
  shown: boolean;
  onScroll: (event: PageEvents["scroll"]) => void;
  onFullscreen: (on: boolean) => void;
  onFindResult: (event: PageEvents["findResult"]) => void;
}

export function TabView(props: TabViewProps): JSX.Element {
  const active = usePageActive();
  // 按 id 列出，同一个 id 的标签页对象不会换。
  const tab = untracked(() => props.tab);
  const { id } = tab;
  const start = untracked(() => tab.url);
  let detach = (): void => {};
  cleanup(() => detach());
  return (
    <WebPage
      ref={(page) => {
        detach = attachPage(id, page);
      }}
      class="absolute inset-0"
      style={{ visibility: props.shown ? "visible" : "hidden" }}
      testID={props.shown ? "web-page" : "web-page-waiting"}
      tabId={id}
      url={start}
      active={props.shown && active()}
      incognito={tab.incognito}
      desktopSite={tab.desktopSite}
      underGlass={props.shown && glassFloating()}
      onNavigation={(navigation) => navigated(id, navigation)}
      onError={(problem) => failed(id, problem)}
      onOpenTab={({ url, foreground }) => openTab(url, { opener: id, foreground })}
      onClose={({ blank }) => pageClosed(id, blank)}
      onResources={(event) => receiveResources(id, event)}
      onDownload={(request) => receiveDownload(id, request)}
      onLongPress={(press) => {
        // 与普通视图的长按同名，类型是两者之一；实际只会收到外壳发来的。
        if ("link" in press) showPressMenu(tab, press);
      }}
      onExternal={(request) => askExternal(id, request, (allow) => send(id, "openExternal", { id: request.id, allow }))}
      onScroll={(event) => {
        if (props.shown) props.onScroll(event);
      }}
      onFullscreen={({ on }) => props.onFullscreen(on)}
      onFindResult={(event) => {
        if (props.shown) props.onFindResult(event);
      }}
    />
  );
}
