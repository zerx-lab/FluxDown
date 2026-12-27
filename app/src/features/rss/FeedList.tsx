// 条目流的列表：筛选标签、失败横幅、按天吸顶的条目，以及没有条目时的各种画面。
import type { JSX } from "nsh";
import { computed, List, Scroll, View } from "nsh";
import { t } from "../../i18n";
import type { RssSourceDto } from "../../shared/protocol";
import { sourceDisplayName } from "../../shared/rss";
import { reasonOf, router, usePageHost } from "../../shell";
import { daemonField, session } from "../../store";
import { Banner, type BannerProps, Button, Chip, EmptyState, type EmptyStateProps, PAGE_COLUMN, PAGE_MARGIN, SearchField, SectionHeader, Skeleton, usePageScroll } from "../../ui";
import { isRefreshing, refreshSources } from "./actions";
import { retryItems, rssSource, rssSources, sourceItems, unreadOf } from "./feed";
import { failureText } from "./text";
import { ItemRow } from "./ItemRow";
import { type Day, type FeedEntry, isUnread, itemKey } from "./model";

const DAY_LABEL = { today: "today", yesterday: "yesterday", thisWeek: "thisWeek", older: "older" } as const satisfies Record<Day, string>;

export interface FeedListProps {
  entries: readonly FeedEntry[];
  /** 只看这一个源；`undefined` 为全部。 */
  source: RssSourceDto | undefined;
  onSource: (sourceId: string | null) => void;
  query: string | null;
  onQuery: (query: string | null) => void;
  /** 打开这一页之前读到哪里。 */
  baseline: Readonly<Record<string, number>>;
  picked: ReadonlySet<string> | null;
  onPick: (key: string, selected: boolean) => void;
  refreshing: boolean;
  onRefresh: () => void;
  hideFiltered: boolean;
  onShowFiltered: () => void;
}

export function FeedList(props: FeedListProps): JSX.Element {
  const page = usePageScroll(() => props.entries, (entry) => entry.key);
  const headers = computed(() => props.entries.flatMap((entry, index) => (entry.kind === "day" ? [index] : [])));
  const asItem = (entry: FeedEntry) => (entry.kind === "item" ? entry : undefined);
  const asDay = (entry: FeedEntry) => (entry.kind === "day" ? entry : undefined);
  return (
    <List
      {...page.list}
      class="flex-1"
      estimatedItemSize={72}
      stickyHeaderIndices={headers()}
      refreshing={props.refreshing}
      onRefresh={session.readonly() || rssSources().length === 0 ? undefined : () => props.onRefresh()}
      keyboardShouldPersistTaps="handled"
      testID="rss-feed"
      header={
        <>
          {page.header()}
          <FeedTop {...props} />
        </>
      }
      empty={<FeedEmpty {...props} />}
    >
      {(entry) => (
        <View class={PAGE_COLUMN}>
          <If when={asItem(entry())} else={<If when={asDay(entry())}>{(day) => <SectionHeader title={t(DAY_LABEL[day().day])} />}</If>}>
            {(row) => (
              <ItemRow
                item={row().item}
                source={rssSource(row().item.sourceId)}
                showSource={props.source === undefined && rssSources().length > 1}
                unread={isUnread(row().item, props.baseline[row().item.sourceId] ?? 0)}
                first={row().first}
                selecting={props.picked !== null}
                selected={props.picked?.has(itemKey(row().item)) ?? false}
                onPick={(on) => props.onPick(itemKey(row().item), on)}
              />
            )}
          </If>
        </View>
      )}
    </List>
  );
}

/** 读条目失败的源；失败后不自动重试。 */
const unreadable = (props: FeedListProps): string[] =>
  (props.source === undefined ? rssSources() : [props.source]).map((source) => source.sourceId).filter((id) => sourceItems(id)?.error);

function FeedTop(props: FeedListProps): JSX.Element {
  const host = usePageHost();
  const banner = (): BannerProps | null => {
    const broken = unreadable(props);
    if (broken.length > 0 && props.entries.length > 0) {
      return { tone: "error", title: t("appRssLoadFailed"), message: reasonOf(sourceItems(broken[0]!)?.error, host.name()), actions: [{ label: t("rssEmptyRetry"), onPress: () => retryItems(broken) }] };
    }
    const { source } = props;
    if (source !== undefined) {
      if (source.lastError === "") return null;
      return {
        tone: "error",
        title: t("rssEmptyError"),
        message: failureText(source),
        actions: [
          { label: t("rssEmptyRetry"), busy: isRefreshing(source), disabled: session.readonly(), onPress: () => void refreshSources(host, [source]) },
          { label: t("appRssSourceSettings"), onPress: () => router.open({ name: "rssSource", sourceId: source.sourceId }) },
        ],
      };
    }
    const failing = rssSources().filter((item) => item.enabled && item.lastError !== "");
    if (failing.length === 0) return null;
    const [first] = failing;
    return {
      tone: "warning",
      title: failing.length === 1 ? t("appRssOneFailing", { name: sourceDisplayName(first!) }) : t("mobileRssFailedBanner", { n: failing.length }),
      actions: [
        {
          label: t("mobileRssShowFailing"),
          onPress: () => router.open(failing.length === 1 ? { name: "rssSource", sourceId: first!.sourceId } : { name: "rssSources" }),
        },
      ],
    };
  };
  const chipCount = (source: RssSourceDto) => unreadOf(source, props.baseline[source.sourceId] ?? 0) || undefined;

  return (
    <View class={`gap-4 pb-1 pt-4 ${PAGE_COLUMN}`}>
      <If when={banner()}>
        {(shown) => (
          <View class={PAGE_MARGIN}>
            <Banner {...shown()} />
          </View>
        )}
      </If>
      <If when={props.query !== null}>
        <View class={`flex-row items-center gap-1 ${PAGE_MARGIN}`}>
          <View class="min-w-0 flex-1">
            <SearchField placeholder={t("rssSearchHint")} value={props.query ?? ""} onChange={(text) => props.onQuery(text)} autoFocus testID="rss-search" />
          </View>
          <Button variant="ghost" size="sm" label={t("cancel")} onPress={() => props.onQuery(null)} testID="rss-search-close" />
        </View>
      </If>
      <If when={rssSources().length > 1}>
        <Scroll horizontal scrollbar={false} keyboardShouldPersistTaps="handled">
          <View class={`flex-row gap-2 py-1.5 ${PAGE_MARGIN}`}>
            <Chip label={t("rssSourceFilterAll")} selected={props.source === undefined} onPress={() => props.onSource(null)} testID="rss-chip:all" />
            <Each of={rssSources()} key={(source) => source.sourceId}>
              {(source) => (
                <Chip
                  label={sourceDisplayName(source())}
                  icon={source().lastError === "" ? undefined : "triangle-alert"}
                  count={chipCount(source())}
                  selected={props.source?.sourceId === source().sourceId}
                  onPress={() => props.onSource(source().sourceId)}
                  testID={`rss-chip:${source().sourceId}`}
                />
              )}
            </Each>
          </View>
        </Scroll>
      </If>
    </View>
  );
}

function FeedEmpty(props: FeedListProps): JSX.Element {
  const host = usePageHost();
  const shown = () => (props.source === undefined ? rssSources() : [props.source]);
  const loading = () => daemonField("rssSources") === undefined || shown().some(({ sourceId }) => !sourceItems(sourceId)?.items && !sourceItems(sourceId)?.error);
  const state = (): EmptyStateProps | null => {
    if (loading()) return null;
    if (rssSources().length === 0) {
      return {
        icon: "rss",
        title: t("mobileRssEmptyTitle"),
        message: t("appRssEmptyMessage"),
        actions: [{ label: t("appRssAdd"), icon: "plus", disabled: session.readonly(), onPress: () => router.present({ name: "addRssSource" }) }],
      };
    }
    const broken = unreadable(props);
    if (broken.length > 0) {
      return { icon: "circle-alert", title: t("appRssLoadFailed"), message: reasonOf(sourceItems(broken[0]!)?.error, host.name()), actions: [{ label: t("rssEmptyRetry"), onPress: () => retryItems(broken) }] };
    }
    const query = (props.query ?? "").trim();
    if (query !== "") return { icon: "search", title: t("rssNoMatch", { query }) };
    if (props.hideFiltered && shown().some(({ sourceId }) => (sourceItems(sourceId)?.items?.length ?? 0) > 0)) {
      return { icon: "funnel-x", title: t("appRssAllFiltered"), actions: [{ label: t("mobileRssShowAll"), onPress: () => props.onShowFiltered() }] };
    }
    if (shown().some(isRefreshing)) return { icon: "rss", title: t("rssEmptyFetching"), message: t("appRssFetchingMessage") };
    return { icon: "rss", title: t("rssEmptyTitle"), message: t("appRssNoItemsMessage") };
  };
  return (
    <If when={state()} else={<Placeholder />}>
      {(content) => <EmptyState {...content()} />}
    </If>
  );
}

/** 与真实的行同高。 */
function Placeholder(): JSX.Element {
  return (
    <View class={`gap-8 pt-6 ${PAGE_COLUMN} ${PAGE_MARGIN}`} accessible accessibilityLabel={t("rssTaskLoading")}>
      <Each of={[70, 85, 60, 75]} key="index">
        {(width) => (
          <View class="gap-2">
            <Skeleton width={`${width()}%`} height={18} />
            <Skeleton width="40%" height={14} />
          </View>
        )}
      </Each>
    </View>
  );
}
