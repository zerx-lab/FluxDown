// 工具栏：后退、地址胶囊、资源、标签页数、更多；宽屏再加前进与刷新。
import type { JSX } from "nsh";
import { createAnimatedValue, effect, reduceMotion, untracked, View } from "nsh";
import { t } from "../../i18n";
import { duration } from "../../theme";
import { Icon, IconButton, type IconName, isWide, Text } from "../../ui";
import { isPage, siteOf } from "./address";
import { MoreMenu } from "./MoreMenu";
import type { LibraryPart } from "./library";
import { resourceCount } from "./media";
import { type BrowserTab, isLoading, send, tabs } from "./tabs";

export type BrowserSheet = "tabs" | LibraryPart | "resources" | "links";

export interface ToolbarProps {
  tab: BrowserTab | null;
  /** 与系统返回同一顺序，最后一步是离开浏览器。 */
  onBack: () => void;
  onAddress: () => void;
  onFind: () => void;
  onLeave: () => void;
  onSheet: (sheet: BrowserSheet) => void;
}

export function Toolbar(props: ToolbarProps): JSX.Element {
  const loading = () => isLoading(props.tab);
  const blank = () => props.tab === null || props.tab.url === null;
  const run = (name: "forward" | "reload" | "stop") => {
    const id = untracked(() => props.tab?.id);
    if (id !== undefined) send(id, name);
  };
  return (
    <View class="flex-1 flex-row items-center px-1 wide:gap-1 wide:px-3">
      <IconButton icon="arrow-left" label={t("back")} onPress={() => props.onBack()} testID="browser-back" />
      <If when={isWide()}>
        <IconButton
          icon="arrow-right"
          label={t("appWebForward")}
          disabled={props.tab?.navigation?.canGoForward !== true}
          onPress={() => run("forward")}
        />
        <IconButton
          icon={loading() ? "x" : "rotate-cw"}
          label={loading() ? t("progressWindowStop") : t("btGuardReload")}
          disabled={blank()}
          onPress={() => run(untracked(loading) ? "stop" : "reload")}
        />
      </If>
      <If when={blank() ? null : props.tab} else={<BlankTitle incognito={props.tab?.incognito === true} />}>
        {(tab) => <AddressPill tab={tab()} onPress={() => props.onAddress()} />}
      </If>
      <ResourcesButton tab={props.tab} disabled={blank()} onPress={() => props.onSheet("resources")} />
      <TabsButton onPress={() => props.onSheet("tabs")} />
      <MoreMenu
        tab={props.tab}
        onFind={() => props.onFind()}
        onLinks={() => props.onSheet("links")}
        onLibrary={() => props.onSheet("bookmarks")}
        onLeave={() => props.onLeave()}
      />
    </View>
  );
}

/** 新标签页自己有输入框，这里只说明是哪种标签页。 */
function BlankTitle(props: { incognito: boolean }): JSX.Element {
  return (
    <View class="min-w-0 flex-1 px-2">
      <Text variant="body-strong" align="center" lines={1} maxScale={1.4}>
        {props.incognito ? t("appWebIncognitoTab") : t("appWebNewTab")}
      </Text>
    </View>
  );
}

/** 没打开的网页，以及 `about:blank` 这样不来自网站的，说不上安不安全；证书有问题的一律算不安全。 */
function safetyOf(tab: BrowserTab): "secure" | "insecure" | "unknown" {
  if (tab.problem !== null) return tab.problem.code === "certificate" ? "insecure" : "unknown";
  if (tab.navigation === null || !isPage(tab.url ?? "")) return "unknown";
  return tab.navigation.security === "secure" ? "secure" : "insecure";
}

function AddressPill(props: { tab: BrowserTab; onPress: () => void }): JSX.Element {
  const site = () => siteOf(props.tab.url ?? "") || (props.tab.url ?? "");
  const safety = () => safetyOf(props.tab);
  const icon = (): IconName => {
    if (props.tab.incognito) return "hat-glasses";
    if (safety() === "unknown") return "globe";
    return safety() === "secure" ? "lock" : "triangle-alert";
  };
  const spoken = () =>
    [
      t("appWebAddress", { site: site() }),
      safety() === "secure" ? t("appWebSecure") : "",
      safety() === "insecure" ? t("appWebInsecure") : "",
      props.tab.incognito ? t("appWebIncognitoTab") : "",
    ]
      .filter(Boolean)
      .join(", ");
  return (
    <View
      class="min-h-11 min-w-0 flex-1 flex-row items-center justify-center gap-1.5 rounded-full bg-muted px-3 transition-colors duration-120 ease-out active:bg-border"
      hitSlop={2}
      onPress={() => props.onPress()}
      accessible
      role="button"
      accessibilityLabel={spoken()}
      testID="browser-pill"
    >
      <Icon name={icon()} size={16} tone={safety() === "insecure" ? "warning" : "muted"} />
      <View class="min-w-0 shrink">
        {/* 从中间省略：域名的结尾才说明是哪个网站。 */}
        <Text variant="meta" weight="medium" lines={1} ellipsis="middle" maxScale={1.3}>
          {site()}
        </Text>
        <If when={safety() === "insecure"}>
          <Text variant="caption" tone="warning" lines={1} maxScale={1.2}>
            {t("appWebInsecure")}
          </Text>
        </If>
      </View>
    </View>
  );
}

const capped = (count: number): string => (count > 99 ? "99+" : String(count));

function ResourcesButton(props: { tab: BrowserTab | null; disabled: boolean; onPress: () => void }): JSX.Element {
  const count = () => (props.tab === null ? 0 : resourceCount(props.tab.id));
  const scale = createAnimatedValue(1);
  let last = { id: untracked(() => props.tab?.id), count: untracked(count) };
  // 在这个网页里第一次发现时放大一次；换标签页看到已有的数量不算。
  effect(() => {
    const now = { id: props.tab?.id, count: count() };
    const found = now.id === last.id && last.count === 0 && now.count > 0;
    last = now;
    if (found && !untracked(reduceMotion)) void scale.keyframes([1, 1.2, 1], { duration: duration.slow, easing: "easeOut" });
  });
  return (
    <View style={{ scale }}>
      <IconButton
        icon="list-video"
        label={t("appWebResources", { n: count() })}
        disabled={props.disabled}
        onPress={() => props.onPress()}
        testID="browser-resources"
      />
      <If when={count() > 0}>
        <View
          class="absolute right-0.5 top-1 h-4 min-w-4 items-center justify-center rounded-full bg-primary px-1"
          style={{ pointerEvents: "none" }}
          accessibilityElementsHidden
        >
          <Text variant="caption" tone="on-primary" weight="strong" numeric maxScale={1}>
            {capped(count())}
          </Text>
        </View>
      </If>
    </View>
  );
}

function TabsButton(props: { onPress: () => void }): JSX.Element {
  const count = () => tabs().length;
  return (
    <View
      class="size-12 shrink-0 items-center justify-center rounded-full transition-colors duration-120 ease-out active:bg-muted"
      onPress={() => props.onPress()}
      accessible
      role="button"
      accessibilityLabel={t("appWebTabCount", { n: count() })}
      testID="browser-tabs"
    >
      <View class="h-6 min-w-6 items-center justify-center rounded-inset border-2 border-foreground px-0.5">
        <Text variant="caption" weight="strong" numeric maxScale={1}>
          {capped(count())}
        </Text>
      </View>
    </View>
  );
}
