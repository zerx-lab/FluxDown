// 订阅标签的根页：全部订阅源的条目按时间排列，顶部按源筛选。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { t } from "../../i18n";
import { activeComputed, HostBanner, HostTag, offlineReason, router, usePageActive, usePageHost, usePageState } from "../../shell";
import { prefs, session } from "../../store";
import { type ActionEntry, Button, Page } from "../../ui";
import { chooseDownloads, type ItemAction, isRefreshing, refreshSources, runItems } from "./actions";
import { clock } from "./clock";
import { FeedList } from "./FeedList";
import { followItems, markSeen, rssSource, rssSources, seen, sourceItems } from "./feed";
import { buildFeed, isPending, itemKey } from "./model";

const OLDEST_FIRST = "mobile.rss.oldest_first";
const HIDE_FILTERED = "mobile.rss.hide_filtered";

export function FeedPage(): JSX.Element {
  const host = usePageHost();
  const active = usePageActive();
  const chosen = usePageState<string | null>("source", () => null);
  /** `null`：搜索框没有打开。 */
  const query = usePageState<string | null>("query", () => null);
  const picked = usePageState<ReadonlySet<string> | null>("picked", () => null);

  /** 选中的源被删除时回到全部。 */
  const source = () => {
    const id = chosen();
    return id === null ? undefined : rssSource(id);
  };
  const shownSources = () => {
    const only = source();
    return only === undefined ? rssSources() : [only];
  };
  const ids = () => shownSources().map((item) => item.sourceId);
  const search = () => (query() ?? "").trim();
  const oldestFirst = () => prefs.get(OLDEST_FIRST, false);
  const hideFiltered = () => prefs.get(HIDE_FILTERED, false);
  followItems(() => (active() ? ids() : []));

  const today = activeComputed(() => new Date(clock() * 1000).setHours(0, 0, 0, 0));
  const entries = activeComputed(() =>
    buildFeed(
      ids().map((id) => sourceItems(id)?.items ?? []),
      { query: search(), oldestFirst: oldestFirst(), hideFiltered: hideFiltered(), now: new Date(today()) },
    ),
  );

  // 打开这一页就算读过，角标随即清零；「新」的标记留到离开，来得及看清哪些是新的。
  const baseline = signal(untracked(seen));
  effect(() => {
    if (active()) baseline.set(untracked(seen));
  });
  effect(() => {
    if (!active() || search() !== "") return;
    const read = ids();
    for (const id of read) sourceItems(id);
    untracked(() => markSeen(read));
  });

  const items = () => entries().flatMap((entry) => (entry.kind === "item" ? [entry.item] : []));
  const pickedItems = () => items().filter((item) => picked()?.has(itemKey(item)));
  const pick = (key: string, on: boolean) => {
    const next = new Set(picked());
    if (on) next.add(key);
    else next.delete(key);
    picked.set(next);
  };
  const runPicked = async (action: ItemAction) => {
    const chosenItems = pickedItems();
    const todo = action === "ignore" ? chosenItems.filter(isPending) : await chooseDownloads(chosenItems);
    if (todo === null) return;
    picked.set(null);
    await runItems(host, todo, action);
  };

  const enabled = () => shownSources().filter((item) => item.enabled);
  const refresh = () => void refreshSources(host, enabled());
  const menu = (): ActionEntry[] => [
    { id: "search", label: t("rssSearchHint"), icon: "search", onSelect: () => query.set(query() ?? "") },
    { id: "select", label: t("mobileRssSelect"), icon: "square-check", onSelect: () => picked.set(new Set()) },
    {
      id: "refresh",
      label: t("rssRefreshNow"),
      icon: "rotate-cw",
      disabled: session.readonly() || enabled().length === 0,
      detail: offlineReason(host)?.title ?? (enabled().length === 0 ? t("mobileRssNothingToRefresh") : undefined),
      onSelect: refresh,
    },
    "divider",
    { id: "newest", label: t("rssSortNewest"), checked: !oldestFirst(), onSelect: () => void prefs.set(OLDEST_FIRST, null) },
    { id: "oldest", label: t("rssSortOldest"), checked: oldestFirst(), onSelect: () => void prefs.set(OLDEST_FIRST, true) },
    "divider",
    { id: "filtered", label: t("appRssHideFiltered"), checked: hideFiltered(), onSelect: () => void prefs.set(HIDE_FILTERED, hideFiltered() ? null : true) },
  ];

  return (
    <Page
      title={t("mobileNavRss")}
      tag={<HostTag />}
      banner={<HostBanner />}
      actions={[
        ...(rssSources().length > 0 ? [{ id: "rss-more", icon: "ellipsis", label: t("detailActionMore"), menu: menu() } as const] : []),
        { id: "rss-manage", icon: "settings-2", label: t("appRssManage"), onPress: () => router.open({ name: "rssSources" }) },
      ]}
      selection={
        picked() && {
          title: t("rssSelectedCount", { n: pickedItems().length }),
          allSelected: items().length > 0 && pickedItems().length === items().length,
          onDone: () => picked.set(null),
          onSelectAll: (all) => picked.set(new Set(all ? items().map(itemKey) : [])),
        }
      }
      footer={
        picked() ? (
          <>
            <Button
              block
              icon="download"
              label={t("rssDownloadSelected")}
              disabled={session.readonly() || pickedItems().length === 0}
              onPress={() => void runPicked("download")}
              testID="rss-download-picked"
            />
            <Button
              block
              variant="secondary"
              icon="eye-off"
              label={t("rssIgnoreSelected")}
              disabled={session.readonly() || !pickedItems().some(isPending)}
              onPress={() => void runPicked("ignore")}
              testID="rss-ignore-picked"
            />
          </>
        ) : undefined
      }
      scroll={false}
    >
      <FeedList
        entries={entries()}
        source={source()}
        onSource={(id) => chosen.set(id)}
        query={query()}
        onQuery={(text) => query.set(text)}
        baseline={baseline()}
        picked={picked()}
        onPick={pick}
        refreshing={enabled().some(isRefreshing)}
        onRefresh={refresh}
        hideFiltered={hideFiltered()}
        onShowFiltered={() => void prefs.set(HIDE_FILTERED, null)}
      />
    </Page>
  );
}
