// 本页可下载的内容：主要内容在前，广告片段与短音效收进「其他」，可以多选（DESIGN §16.4）。
import type { JSX } from "nsh";
import { batch, computed, effect, List, safeArea, signal, untracked, View, windowSize } from "nsh";
import { Haptics } from "nsh/mobile";
import { native } from "../../../bridge";
import { t } from "../../../i18n";
import { reasonOf, toast } from "../../../shell";
import { animateNextUpdate } from "../../../theme";
import { type BarAction, Button, EmptyState, Icon, isLargeText, Row, Sheet, Text } from "../../../ui";
import { resolvePage, resolverName } from "../resolver";
import { tabs } from "../tabs";
import { type Arrangement, arrange, type MediaItem } from "./grouping";
import { linkOf, type MediaName, namesOf } from "./labels";
import { ResourceRow } from "./ResourceRow";
import { chooseSource, chosenSource, clearPicked, mediaOf, pick } from "./resources";

export interface ResourcesSheetProps {
  open: boolean;
  /** 看哪个标签页的资源；没有标签页时为 null。 */
  tabId: string | null;
  /** 打开时排在最前面的条目：视频按钮认出了不止一个。 */
  first?: readonly string[];
  onClose: () => void;
}

/** 窗口至少这么高，半屏才放得下几行内容和主按钮。 */
const MIN_HALF_WINDOW = 740;
/** 一次增减的行超过这个数就不做过渡。 */
const ANIMATED_ROWS = 60;

const NOTHING: Arrangement = { main: [], other: [] };
const NO_NAMES: ReadonlyMap<string, MediaName> = new Map();

export function ResourcesSheet(props: ResourcesSheetProps): JSX.Element {
  /** 从打开到退场结束。 */
  const visible = signal(false);
  /** 「其他」是否展开；还没有「其他」时为 null。 */
  const expanded = signal<boolean | null>(null);
  const busy = signal(false);
  const failure = signal<string | null>(null);

  const page = computed(() => mediaOf(props.tabId));
  /** 只勾选时不变，列表不用重排。 */
  const items = computed(() => page().items);
  const tab = () => tabs().find((tab) => tab.id === props.tabId);
  const names = computed(() => (visible() ? namesOf(page(), tab()?.title ?? "") : NO_NAMES));
  const resolver = computed(() => (visible() ? resolverName(tab()?.url ?? null) : null));
  let shown: readonly string[] = [];
  const rows = computed((): Arrangement => {
    if (!visible()) return NOTHING;
    const next = arrange(items(), shown);
    shown = next.main.map((item) => item.key);
    return next;
  });
  const listed = () => (expanded() ? [...rows().main, ...rows().other] : rows().main).filter((item) => !item.protected);
  /** 将要下载的，次序与列表一致。 */
  const picked = computed(() => [...rows().main, ...rows().other].filter((item) => page().picked.has(item.key)));
  /** 列表的行；null 是「其他」的标题。 */
  const lines = computed((): (MediaItem | null)[] => {
    const { main, other } = rows();
    if (other.length === 0) return main;
    return expanded() ? [...main, null, ...other] : [...main, null];
  });

  effect(() => {
    if (!props.open) return;
    untracked(() => {
      const { tabId } = props;
      shown = props.first ?? [];
      visible.set(true);
      // 只有一个可下载时直接勾上，少点一次。
      const [only, ...more] = rows().main.filter((item) => !item.protected);
      if (tabId !== null && only !== undefined && more.length === 0 && picked().length === 0) pick(tabId, [only.key], true);
    });
  });
  // 「其他」第一次出现时定下是否展开，之后只由用户改，列表才不会自己伸缩。
  effect(() => {
    const { main, other } = rows();
    if (other.length === 0 || expanded() !== null) return;
    untracked(() => expanded.set(main.length === 0 || other.some((item) => page().picked.has(item.key))));
  });

  /** 已经交给引擎的标签页：退场之后再清勾选，退场途中按钮上的字不变。 */
  let sent: string | null = null;
  const exited = () => {
    if (sent !== null) clearPicked(sent);
    sent = null;
    shown = [];
    batch(() => {
      visible.set(false);
      expanded.set(null);
      failure.set(null);
    });
  };
  const allPicked = () => listed().every((item) => page().picked.has(item.key));
  const pickAll = (tabId: string) => {
    Haptics.selection();
    pick(
      tabId,
      listed().map((item) => item.key),
      !allPicked(),
    );
  };
  const toggleOther = () => {
    if (rows().other.length <= ANIMATED_ROWS) animateNextUpdate();
    expanded.set(!expanded());
  };
  const download = async (tabId: string) => {
    if (busy()) return;
    busy.set(true);
    failure.set(null);
    try {
      const links = picked().map((item) => linkOf(chosenSource(page(), item).resource, names().get(item.key)));
      await native.browser.download({ tabId, items: links });
      if (visible()) sent = tabId;
      else clearPicked(tabId);
      props.onClose();
    } catch (error) {
      void Haptics.notification("error");
      const text = reasonOf(error);
      // 用户没等结果就关掉了面板。
      if (props.open) failure.set(text);
      else toast.show({ tone: "error", text });
    } finally {
      busy.set(false);
    }
  };

  /** 大字号时文字按钮会把标题挤成一列，换成图标。 */
  const allButton = (tabId: string): BarAction => ({
    id: "media-all",
    icon: isLargeText() ? "list-checks" : undefined,
    label: t(allPicked() ? "deselectAll" : "selectAll"),
    disabled: busy(),
    onPress: () => untracked(() => pickAll(tabId)),
  });
  const canDownload = () => [...rows().main, ...rows().other].some((item) => !item.protected);
  const footer = (tabId: string) => (
    <>
      <If when={failure()}>
        {(text) => (
          <View accessibilityLiveRegion="polite">
            <Text variant="meta" tone="destructive">
              {text()}
            </Text>
          </View>
        )}
      </If>
      <Button
        block
        label={picked().length > 0 ? t("appMediaDownload", { n: picked().length }) : t("appMediaPick")}
        busy={busy()}
        disabled={picked().length === 0}
        onPress={() => void untracked(() => download(tabId))}
        testID="media-download"
      />
    </>
  );

  const resolve = () =>
    untracked(() => {
      const { tabId, open } = props;
      const url = tab()?.url ?? null;
      // 面板退场时还点得到，不再发一次。
      if (!open || tabId === null || url === null) return;
      props.onClose();
      resolvePage(tabId, url);
    });

  return (
    <Sheet
      open={props.open}
      onClose={props.onClose}
      onExited={exited}
      title={t("appMediaTitle")}
      pinned={
        resolver() === null ? undefined : (
          <Row title={t("appBrowserResolve", { name: resolver() ?? "" })} icon="package-2" onPress={resolve} testID="media-resolve" />
        )
      }
      size={untracked(() => (isLargeText() || windowSize().height < MIN_HALF_WINDOW ? "full" : "half"))}
      scroll={false}
      padded={false}
      trailing={props.tabId !== null && listed().length > 1 ? [allButton(props.tabId)] : undefined}
      footer={props.tabId !== null && canDownload() ? footer(props.tabId) : undefined}
      testID="media-sheet"
    >
      <List
        class="min-h-0 flex-1"
        each={lines()}
        keyExtractor={(item) => item?.key ?? "other"}
        estimatedItemSize={64}
        contentStyle={{ paddingBottom: canDownload() ? 16 : safeArea().bottom + 16 }}
        empty={<EmptyState icon="film" title={t("appMediaEmpty")} message={t("appMediaEmptyDetail")} />}
        testID="media-list"
      >
        {(item) => (
          <If
            when={item()}
            else={
              <OtherHeader
                count={rows().other.length}
                picked={rows().other.filter((item) => page().picked.has(item.key)).length}
                open={expanded() === true}
                onPress={() => untracked(toggleOther)}
              />
            }
          >
            {(media) => (
              <ResourceRow
                item={media()}
                source={chosenSource(page(), media())}
                name={names().get(media().key)?.text ?? ""}
                picked={page().picked.has(media().key)}
                disabled={busy()}
                onPick={(on) => pick(props.tabId ?? "", [media().key], on)}
                onQuality={(rendition) => chooseSource(props.tabId ?? "", media().key, rendition)}
              />
            )}
          </If>
        )}
      </List>
    </Sheet>
  );
}

/** 「其他」的标题行，点它展开或收起。 */
function OtherHeader(props: { count: number; picked: number; open: boolean; onPress: () => void }): JSX.Element {
  const summary = () =>
    props.picked > 0 && !props.open ? t("appMediaOtherPicked", { n: props.picked }) : t("appMediaOtherDetail", { n: props.count });
  return (
    <View class="px-4">
      <View
        role="button"
        accessibilityLabel={t("categoryOther")}
        accessibilityDescription={summary()}
        accessibilityState={{ expanded: props.open }}
        onPress={() => props.onPress()}
        testID="media-other"
        class="min-h-12 flex-row items-center gap-3 rounded-control transition-colors duration-120 ease-out active:bg-muted"
      >
        <View class="min-w-0 flex-1 flex-row flex-wrap items-baseline gap-x-2 py-2">
          <Text weight="medium">{t("categoryOther")}</Text>
          <Text variant="meta" tone="muted" numeric>
            {summary()}
          </Text>
        </View>
        <View class={`transition-transform duration-200 ease-out motion-reduce:transition-none ${props.open ? "rotate-180" : ""}`}>
          <Icon name="chevron-down" size={20} tone="muted" />
        </View>
      </View>
    </View>
  );
}
