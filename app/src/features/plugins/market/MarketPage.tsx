// 设置 › 插件 › 插件市场：列表、搜索、排序、收藏与专属插件（DESIGN §17.3）。装在页面所属的主机上。
import type { JSX } from "nsh";
import { computed, signal, untracked, View } from "nsh";
import { fmt, type MessageKey, t } from "../../../i18n";
import {
  arrangeMarket,
  filterMarket,
  installedVersionYanked,
  latestPerPlugin,
  MARKET_PAGE_SIZE,
  marketAction,
  type MarketSort,
  pageOf,
  privateExpiryText,
  privateSectionView,
  riskKeys,
  riskOf,
  yankedLabelKey,
} from "../../../shared/plugins";
import type { MarketEntryDto, PluginDto } from "../../../shared/protocol";
import { OfflineNotice, router, usePageActive, usePageHost, usePageState } from "../../../shell";
import { Badge, Banner, Button, Chip, EmptyState, Page, Row, SearchField, Section, SelectSheet, Spinner, Text } from "../../../ui";
import { findPlugin } from "../manage/state";
import { MissingComponents } from "./Missing";
import { displayEntry, type HostMarket, marketOf } from "./store";

const SORT_LABELS: Readonly<Record<MarketSort, MessageKey>> = {
  default: "marketSortDefault",
  newest: "marketSortNewest",
  favorites: "marketSortFavorites",
};
const SORTS = Object.keys(SORT_LABELS) as MarketSort[];
/** 列表里的说明只取开头一段，全文在详情里。 */
const SUMMARY_CHARS = 80;

export function MarketPage(): JSX.Element {
  const host = usePageHost();
  const market = marketOf(host);
  market.follow(usePageActive());
  const query = usePageState("query", () => "");
  const sort = usePageState<MarketSort>("sort", () => "default");
  const onlyMine = usePageState("favorites", () => false);
  const limit = usePageState("limit", () => MARKET_PAGE_SIZE);
  const sorting = signal(false);
  const usable = () => market.signedIn() && !market.favorites().failed;
  const catalog = computed(() => latestPerPlugin(market.catalog().entries));
  const filtered = computed(() =>
    arrangeMarket(
      filterMarket(catalog(), query()),
      sort(),
      market.favorites().counts,
      new Set(market.favorites().mine),
      onlyMine() && usable(),
    ),
  );
  const shown = computed(() => pageOf(filtered(), limit()));
  const privateView = computed(() => privateSectionView(market.privates()));
  const privateEntries = computed(() => filterMarket(latestPerPlugin(market.privates().entries), query()));
  const missing = computed(() => [...new Set([...market.outcomes().values()].flatMap((outcome) => outcome.missing))]);
  const notices = () => [...market.outcomes()].filter(([, outcome]) => outcome.notice !== null);
  const narrow = (run: () => void) => {
    run();
    limit.set(MARKET_PAGE_SIZE);
  };

  return (
    <Page
      title={t("marketSectionTitle")}
      variant="pushed"
      actions={[
        {
          id: "market-refresh",
          icon: "refresh-cw",
          label: t("marketRefreshTooltip"),
          busy: market.catalog().loading,
          disabled: host.data.readonly(),
          onPress: () => market.refresh(),
        },
      ]}
    >
      <OfflineNotice />
      <View class="gap-3 self-stretch">
        <Text variant="meta" tone="muted">
          {t("appPluginMarketHost", { host: host.name() })}
        </Text>
        <SearchField
          value={query()}
          onChange={(value) => narrow(() => query.set(value))}
          placeholder={t("marketSearchPlaceholder")}
          testID="market-search"
        />
        <View class="flex-row flex-wrap items-center gap-2">
          <Chip label={t(SORT_LABELS[sort()])} icon="arrow-up-down" onPress={() => sorting.set(true)} testID="market-sort" />
          <Chip
            label={t("marketFavoritesOnly")}
            selected={onlyMine() && usable()}
            disabled={!usable()}
            onPress={() => narrow(() => onlyMine.set(!onlyMine()))}
            testID="market-favorites"
          />
        </View>
        <If when={!usable()}>
          <Text variant="caption" tone="muted">
            {market.signedIn() ? t("marketFavoritesLoadFailed") : t("marketFavoriteLoginRequired")}
          </Text>
        </If>
      </View>
      <MissingComponents names={missing()} />
      <Each of={notices()} key={([identity]) => identity}>
        {(item) => (
          <Banner
            tone="info"
            title={item()[1].notice ?? ""}
            actions={[{ label: t("appPluginOpenPage"), onPress: () => router.push({ name: "plugin", identity: untracked(() => item()[0]) }) }]}
          />
        )}
      </Each>

      <If when={privateView() !== "hidden"}>
        <Section
          title={t("privatePluginsTitle")}
          footer={privateView() === "list" ? t("privatePluginsDesc") : undefined}
          testID="market-private"
        >
          <If when={privateView() === "loading"}>
            <Row title={t("privatePluginsLoading")} busy />
          </If>
          <If when={privateView() === "error"}>
            <Row
              title={t("privatePluginsLoadFailed")}
              trailing={
                <Button
                  label={t("privatePluginsRetry")}
                  variant="secondary"
                  size="sm"
                  disabled={host.data.readonly()}
                  onPress={() => market.retryPrivate()}
                />
              }
            />
          </If>
          <If when={privateView() === "signIn"}>
            <Row
              title={t("accountLogin")}
              description={t("privatePluginsSignInHint")}
              icon="log-in"
              onPress={() => router.present({ name: "signIn" })}
              testID="market-sign-in"
            />
          </If>
          <If when={privateView() === "list"}>
            <Each of={privateEntries()} key={(entry) => entry.pluginId}>
              {(entry) => <MarketRow market={market} entry={entry()} />}
            </Each>
            <If when={privateEntries().length === 0}>
              <Row title={t("marketSearchNoResult")} />
            </If>
          </If>
        </Section>
      </If>

      <If when={market.catalog().error}>
        {(message) => (
          <Banner
            tone="error"
            title={t("marketLoadFailed", { message: message() })}
            actions={[{ label: t("mobileRetry"), onPress: () => market.refresh(), disabled: host.data.readonly() }]}
          />
        )}
      </If>
      <If when={market.catalog().loading && !market.catalog().loaded}>
        <View class="flex-row items-center justify-center gap-2 py-4">
          <Spinner tone="muted" />
          <Text tone="muted">{t("pluginCommonLoading")}</Text>
        </View>
      </If>
      <If when={market.catalog().loaded && catalog().length === 0}>
        <EmptyState icon="package-open" title={t("marketEmpty")} />
      </If>
      <If when={catalog().length > 0}>
        <If
          when={filtered().length > 0}
          else={
            <EmptyState
              icon="search"
              title={t(onlyMine() && usable() && query().trim() === "" ? "marketFavoritesEmpty" : "marketSearchNoResult")}
            />
          }
        >
          <Section title={privateView() === "hidden" ? undefined : t("appPluginMarketPublic")} testID="market-list">
            <Each of={shown().visible} key={(entry) => entry.pluginId}>
              {(entry) => <MarketRow market={market} entry={entry()} />}
            </Each>
          </Section>
          <If when={shown().remaining > 0}>
            <Button
              label={t("marketShowMore", { count: shown().remaining })}
              variant="secondary"
              onPress={() => limit.set(limit() + MARKET_PAGE_SIZE)}
            />
          </If>
        </If>
      </If>

      <SelectSheet
        open={sorting()}
        onClose={() => sorting.set(false)}
        title={t("marketSortLabel")}
        options={SORTS.map((key) => ({ key, label: t(SORT_LABELS[key]) }))}
        selected={sort()}
        onSelect={(key) => narrow(() => sort.set(key))}
      />
    </Page>
  );
}

/** 一项：名称、说明、作者与风险；右侧装、更新或「已安装」。失败原因写在这一项上。 */
function MarketRow(props: { market: HostMarket; entry: MarketEntryDto }): JSX.Element {
  const host = usePageHost();
  const id = () => props.entry.pluginId;
  const installed = (): PluginDto | undefined => findPlugin(host.data, id());
  const action = () => marketAction(props.entry, installed(), host.data.hello()?.serviceVersion ?? "");
  const busy = () => props.market.installing().has(id());
  const failure = () => props.market.failure(id());
  props.market.showsFailure(id, usePageActive());
  const exclusive = () => props.entry.channel === "private";
  const open = () => router.present({ name: "marketPlugin", pluginId: id(), private: exclusive(), step: "detail" });
  const act = () => (action() === "update" ? props.market.requestUpdate(props.entry) : open());
  const label = () => {
    if (busy()) return t(installed() === undefined ? "marketInstallingButton" : "marketUpdatingButton");
    if (failure() !== null) return t("mobileRetry");
    return t(action() === "update" ? "marketUpdateButton" : "marketInstallButton");
  };
  const description = () => {
    const summary = Array.from(displayEntry(props.entry).description.replace(/\s+/g, " ").trim().slice(0, SUMMARY_CHARS * 2));
    const installedPlugin = installed();
    const entries = exclusive() ? props.market.privates().entries : props.market.catalog().entries;
    const installedYanked = installedPlugin === undefined ? null : yankedLabelKey(installedVersionYanked(entries, installedPlugin) ?? "");
    const yanked = yankedLabelKey(props.entry.yanked);
    const expires = privateExpiryText(props.entry.expiresAt, (date) => fmt.date(Math.floor(date.getTime() / 1000)));
    const meta = [
      props.entry.author.trim(),
      `v${props.entry.version}`,
      t(riskKeys(riskOf(props.entry.permissions)).label as MessageKey),
      exclusive() ? t("privatePluginBadge") : null,
      yanked === null ? null : t(yanked as MessageKey),
      expires === null ? null : t("privatePluginExpires", { date: expires }),
    ];
    return [
      summary.length > SUMMARY_CHARS ? `${summary.slice(0, SUMMARY_CHARS).join("")}…` : summary.join(""),
      meta.filter(Boolean).join(" · "),
      action() === "needsAppUpdate" ? t("marketNeedsAppUpdate", { version: props.entry.minAppVersion }) : null,
      installedYanked === null ? null : t("pluginInstalledVersionYanked", { label: t(installedYanked as MessageKey) }),
    ]
      .filter(Boolean)
      .join("\n");
  };

  return (
    <Row
      title={displayEntry(props.entry).name}
      titleLines={2}
      description={description()}
      error={failure()}
      accessory="none"
      onPress={open}
      testID={`market-${id()}`}
      trailing={
        busy() || action() === "install" || action() === "update" ? (
          <Button
            label={label()}
            variant={action() === "update" ? "tonal" : "secondary"}
            size="sm"
            busy={busy()}
            disabled={host.data.readonly()}
            onPress={act}
            testID={`market-action-${id()}`}
          />
        ) : action() === "installed" ? (
          <Badge label={t("marketInstalledButton")} />
        ) : undefined
      }
    />
  );
}