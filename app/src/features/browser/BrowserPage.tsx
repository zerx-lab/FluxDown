// 内置浏览器的主页面：网页、工具栏、输入页、各个面板与返回顺序（DESIGN §16）。
import type { JSX } from "nsh";
import { batch, computed, effect, safeArea, signal, untracked, View } from "nsh";
import { t } from "../../i18n";
import { router, usePageActive, usePageState } from "../../shell";
import { hairline, isWide, keyboardHeight as keyboard, Page, PageHostContext, ProgressLine } from "../../ui";
import { useCollapse } from "./collapse";
import type { PageEvents } from "./component";
import { FindBar } from "./FindBar";
import { type AddressInput, addressInput, AddressPanel, LibrarySheet, StartPage } from "./library";
import { LinksSheet } from "./links/LinksSheet";
import { ResourcesSheet, watchDownloads } from "./media";
import { ProblemView } from "./ProblemView";
import { TabsSheet } from "./TabsSheet";
import { TabView } from "./TabView";
import { type BrowserSheet, Toolbar } from "./Toolbar";
import { activeTab, closeTab, isLoading, leaveExternal, mountedTabs, openTab, send, tabs, visit } from "./tabs";
import { refreshFeatures } from "./webview";

/** 工具栏高度，不含安全区。 */
const BAR = 56;

export function BrowserPage(): JSX.Element {
  const host = PageHostContext();
  const active = usePageActive();
  /** 输入页打开时才有。 */
  const address = usePageState<AddressInput | null>("address", () => null);
  /** 正在哪个标签页里查找。 */
  const finding = usePageState<string | null>("finding", () => null);
  const sheet = usePageState<BrowserSheet | null>("sheet", () => null);
  /** 资源面板里排在前面的条目，只有视频按钮打开它时才有。 */
  const tapped = usePageState<readonly string[]>("tapped", () => []);
  const found = signal<PageEvents["findResult"] | null>(null);
  /** 正在全屏播放视频的标签页；画面由外壳盖在整个窗口上。 */
  const fullscreen = signal<string | null>(null);
  const collapse = useCollapse();

  const tab = activeTab;
  const problem = () => tab()?.problem ?? null;
  const loading = computed(() => isLoading(tab()));
  const searching = () => finding() !== null && finding() === tab()?.id;

  effect(() => {
    if (active()) refreshFeatures();
  });
  watchDownloads();
  // 关掉最后一个标签页后留在新标签页上。
  effect(() => {
    if (tabs().length === 0) untracked(() => openTab(null));
  });
  // 换了标签页、开始载入或打不开时，工具栏要在。
  let last: string | undefined;
  effect(() => {
    const id = tab()?.id;
    const switched = id !== last;
    last = id;
    if (loading() || problem() !== null || switched) collapse.show();
  });

  // —— 返回 ——

  const stopFinding = () => {
    const id = untracked(finding);
    finding.set(null);
    if (id !== null) send(id, "clearFind");
  };
  /** 按返回时先做什么；没有可做的就离开浏览器。面板自己接返回，不在这里。 */
  const backStep = (): (() => void) | null => {
    if (address() !== null) return () => address.set(null);
    const now = tab();
    if (now === null) return null;
    const { id, opener } = now;
    if (fullscreen() === id) return () => send(id, "exitFullscreen");
    if (searching()) return stopFinding;
    if (now.navigation?.canGoBack) return () => send(id, "back");
    if (opener !== null && tabs().some((other) => other.id === opener)) return () => closeTab(id);
    if (now.external) return () => leaveExternal(id);
    return null;
  };
  const back = () => {
    const step = untracked(backStep);
    if (step === null) router.pop();
    else step();
  };

  const openAddress = () => address.set(untracked(() => addressInput(tab()?.url ?? null)));
  const find = () => {
    found.set(null);
    finding.set(untracked(() => tab()?.id ?? null));
  };
  const closeSheet = () => sheet.set(null);
  const openSheet = (name: BrowserSheet, first: readonly string[] = []) =>
    batch(() => {
      tapped.set(first);
      sheet.set(name);
    });
  const libraryPart = () => {
    const open = sheet();
    return open === "bookmarks" || open === "history" ? open : null;
  };
  const go = (url: string) => {
    closeSheet();
    visit(url);
  };

  // —— 排版 ——

  /** 网页里的输入框弹出键盘时，工具栏让出位置。宽屏在顶部，一直显示：收起会让网页内容跳动。 */
  const barGone = () => !isWide() && !searching() && (collapse.hidden() || keyboard() > 0);
  const barHeight = () => BAR + (keyboard() > 0 ? 0 : safeArea().bottom);
  const contentBottom = () => {
    if (isWide()) return keyboard();
    if (searching()) return keyboard() + barHeight();
    if (keyboard() > 0) return keyboard();
    return collapse.vacated() ? 0 : barHeight();
  };
  effect(() => host?.onFooter(isWide() || barGone() ? 0 : barHeight()));

  return (
    <Page
      title={t("appBrowserSettings")}
      variant="bare"
      popOnBack={backStep() === null}
      onBackPress={() => untracked(backStep)?.()}
    >
      <View class="flex-1 overflow-hidden">
        <View
          class="absolute left-0 right-0"
          style={{ top: isWide() ? BAR : 0, bottom: contentBottom() }}
          accessibilityElementsHidden={address() !== null}
        >
          <Each of={mountedTabs()} key={(mounted) => mounted.id}>
            {(mounted) => (
              <TabView
                tab={mounted()}
                shown={mounted().id === tab()?.id}
                onScroll={collapse.scrolled}
                onFullscreen={(on) => fullscreen.set(on ? untracked(mounted).id : null)}
                onFindResult={(result) => found.set(result)}
                onResources={(first) => openSheet("resources", first)}
              />
            )}
          </Each>
          <If when={(tab()?.url ?? null) === null}>
            <StartPage
              incognito={tab()?.incognito === true}
              onAddress={openAddress}
              onLibrary={(part) => sheet.set(part)}
              onVisit={go}
            />
          </If>
          <If when={problem()}>{(value) => <ProblemView tabId={tab()?.id ?? ""} problem={value()} onBack={back} />}</If>
        </View>

        <View
          class={`absolute left-0 right-0 border-border bg-raised transition duration-200 ease-out ${
            barGone() ? "translate-y-full opacity-0 motion-reduce:translate-y-0" : ""
          }`}
          style={
            isWide()
              ? { top: 0, borderBottomWidth: hairline() }
              : {
                  bottom: searching() ? keyboard() : 0,
                  borderTopWidth: hairline(),
                  paddingBottom: keyboard() > 0 ? 0 : safeArea().bottom,
                  pointerEvents: barGone() ? "none" : "auto",
                }
          }
          accessibilityElementsHidden={barGone() || address() !== null}
          testID="browser-bar"
        >
          <View style={{ height: BAR }}>
            <If
              when={searching() ? finding() : null}
              else={
                <Toolbar
                  tab={tab()}
                  onBack={back}
                  onAddress={openAddress}
                  onFind={find}
                  onLeave={() => router.pop()}
                  onSheet={openSheet}
                />
              }
            >
              {(id) => <FindBar tabId={id()} result={found()} onClose={stopFinding} />}
            </If>
          </View>
          <If when={loading()}>
            <View class={`absolute left-0 right-0 ${isWide() ? "bottom-0" : "top-0"}`} style={{ pointerEvents: "none" }}>
              <ProgressLine
                height={2}
                value={Math.max(0.05, (tab()?.navigation?.progress ?? 0) / 100)}
                accessibilityLabel={t("appWebLoading")}
              />
            </View>
          </If>
        </View>

        <If when={address()}>
          {(input) => (
            <AddressPanel
              input={input()}
              incognito={tab()?.incognito === true}
              onVisit={go}
              onDownload={(url) => router.present({ name: "newTask", text: url })}
              onClose={() => address.set(null)}
            />
          )}
        </If>
      </View>
      <TabsSheet open={sheet() === "tabs"} onClose={closeSheet} />
      <LibrarySheet part={libraryPart()} onPart={(part) => sheet.set(part)} onClose={closeSheet} onVisit={go} />
      <ResourcesSheet open={sheet() === "resources"} tabId={tab()?.id ?? null} first={tapped()} onClose={closeSheet} />
      <LinksSheet open={sheet() === "links"} tabId={tab()?.id ?? null} onClose={closeSheet} />
    </Page>
  );
}
