// 插件操作记录：按插件筛选、向前翻页、复制 JSON、清空。`focus` 是打开时预选的插件标识。
import type { JSX } from "nsh";
import { effect, List, signal, untracked, View } from "nsh";
import { native } from "../../../bridge";
import { fmt, t } from "../../../i18n";
import type { PluginAuditEntryDto } from "../../../shared/protocol";
import { pluginDisplayName } from "../../../shared/plugins";
import { confirm, HostTag, OfflineNotice, reasonOf, toast, usePageHost, usePageState } from "../../../shell";
import { Banner, Button, Card, EmptyState, Page, PAGE_COLUMN, PAGE_MARGIN, Row, SelectSheet, Skeleton, StatusDot, Text, usePageScroll } from "../../../ui";
import { installedPlugins, pluginName } from "./state";

const PAGE_SIZE = 100;
/** 选择面板里表示「全部插件」的键；插件标识不会为空。 */
const ALL = "";

export function AuditPage(props: { focus?: string }): JSX.Element {
  const host = usePageHost();
  const filter = usePageState("plugin-audit-filter", () => untracked(() => props.focus) ?? ALL);
  const entries = signal<readonly PluginAuditEntryDto[]>([]);
  const next = signal<number | undefined>(undefined);
  const loading = signal(true);
  /** `paging`：往前翻页时失败的，已经读到的记录还在。 */
  const failure = signal<{ reason: string; paging: boolean } | null>(null);
  const picking = signal(false);
  const clearing = signal(false);
  // 丢弃筛选切换前发出的过期响应。
  let generation = 0;

  const load = async (beforeId: number | undefined) => {
    const mine = ++generation;
    const identity = untracked(filter);
    loading.set(true);
    failure.set(null);
    try {
      const page = await host.rpc.daemon.plugin.auditList({
        ...(identity === ALL ? {} : { identity }),
        ...(beforeId === undefined ? {} : { beforeId }),
        limit: PAGE_SIZE,
      });
      if (mine !== generation) return;
      entries.set(beforeId === undefined ? page.entries : [...untracked(entries), ...page.entries]);
      next.set(page.nextBeforeId);
    } catch (error) {
      if (mine === generation) failure.set({ reason: reasonOf(error, host.name()), paging: beforeId !== undefined });
    } finally {
      if (mine === generation) loading.set(false);
    }
  };

  effect(() => {
    filter();
    if (host.data.readonly()) return;
    untracked(() => {
      entries.set([]);
      next.set(undefined);
      void load(undefined);
    });
  });

  const nameOf = (identity: string) => pluginDisplayName(installedPlugins(host.data), identity).replace(/\s+/g, " ");
  const filterLabel = () => (filter() === ALL ? t("pluginAuditFilterAll") : nameOf(filter()));
  const options = () => [
    { key: ALL, label: t("pluginAuditFilterAll") },
    ...installedPlugins(host.data).map((plugin) => ({ key: plugin.identity, label: pluginName(plugin), detail: plugin.identity })),
  ];

  const copy = async () => {
    await native.clipboard.write({ text: JSON.stringify(untracked(entries), null, 2) });
    toast.show({ text: t("pluginAuditCopied") });
  };
  const clear = async () => {
    const identity = untracked(filter);
    const answer = await confirm({
      title: t("appPluginAuditClearTitle", { host: untracked(() => host.name()), name: untracked(filterLabel) }),
      actions: [{ id: "clear", label: t("pluginAuditClear"), destructive: true }],
    });
    if (answer === null) return;
    clearing.set(true);
    try {
      await host.rpc.daemon.plugin.auditClear(identity === ALL ? {} : { identity });
      await load(undefined);
    } catch (error) {
      toast.show({ tone: "error", text: reasonOf(error, host.name()) });
    } finally {
      clearing.set(false);
    }
  };

  return (
    <Page
      title={t("pluginActivityTitle")}
      variant="pushed"
      tag={<HostTag />}
      scroll={false}
      actions={[
        { id: "plugin-audit-copy", icon: "copy", label: t("pluginAuditCopyJson"), disabled: entries().length === 0, onPress: () => void copy() },
        {
          id: "plugin-audit-clear",
          icon: "trash-2",
          label: t("pluginAuditClear"),
          busy: clearing(),
          disabled: host.data.readonly() || entries().length === 0,
          onPress: () => void clear(),
        },
      ]}
    >
      <AuditList
        entries={entries()}
        nameOf={filter() === ALL ? nameOf : undefined}
        filterLabel={filterLabel()}
        loading={loading()}
        failure={failure()}
        hasMore={next() !== undefined}
        onPick={() => picking.set(true)}
        onRetry={() => void load(undefined)}
        onMore={() => void load(untracked(next))}
      />
      <SelectSheet
        open={picking()}
        onClose={() => picking.set(false)}
        title={t("pluginAuditFilterAll")}
        options={options()}
        selected={filter()}
        onSelect={(key) => filter.set(key)}
      />
    </Page>
  );
}

interface AuditListProps {
  entries: readonly PluginAuditEntryDto[];
  /** 列出全部插件时给出，记录上写插件名。 */
  nameOf?: (identity: string) => string;
  filterLabel: string;
  loading: boolean;
  failure: { reason: string; paging: boolean } | null;
  hasMore: boolean;
  onPick: () => void;
  onRetry: () => void;
  onMore: () => void;
}

function AuditList(props: AuditListProps): JSX.Element {
  const host = usePageHost();
  const page = usePageScroll(() => props.entries, (entry) => String(entry.id));
  return (
    <List
      {...page.list}
      class="flex-1"
      estimatedItemSize={88}
      testID="plugin-audit"
      header={
        <>
          {page.header()}
          <View class={`gap-4 pt-2 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
            <OfflineNotice />
            <Card>
              <Row title={props.filterLabel} titleLines={2} accessory="menu" onPress={() => props.onPick()} testID="plugin-audit-filter" />
            </Card>
            <If when={props.failure?.paging === false ? props.failure.reason : null}>
              {(reason) => <Banner tone="error" title={reason()} actions={[{ label: t("webRetry"), onPress: () => props.onRetry() }]} />}
            </If>
          </View>
        </>
      }
      empty={
        <If when={props.loading} else={<If when={props.failure === null}><EmptyState icon="history" title={t("pluginAuditEmpty")} /></If>}>
          <View class={`gap-3 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
            <Skeleton height={56} />
            <Skeleton height={56} />
          </View>
        </If>
      }
      footer={
        <If when={props.hasMore}>
          <View class={`gap-2 py-3 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
            <If when={props.failure?.paging === true ? props.failure.reason : null}>
              {(reason) => (
                <View accessibilityLiveRegion="polite">
                  <Text variant="meta" tone="destructive" align="center">
                    {reason()}
                  </Text>
                </View>
              )}
            </If>
            <Button
              variant="ghost"
              block
              label={t("pluginAuditLoadMore")}
              busy={props.loading}
              disabled={host.data.readonly()}
              onPress={() => props.onMore()}
              testID="plugin-audit-more"
            />
          </View>
        </If>
      }
    >
      {(entry, index) => (
        <View class={PAGE_COLUMN}>
          <AuditRow entry={entry()} name={props.nameOf?.(entry().identity)} first={index() === 0} />
        </View>
      )}
    </List>
  );
}

function AuditRow(props: { entry: PluginAuditEntryDto; name?: string; first: boolean }): JSX.Element {
  const status = () => (props.entry.outcome === "error" ? "error" : props.entry.outcome === "denied" ? "warning" : "success");
  const lines = () =>
    [
      [fmt.dateTime(Math.floor(props.entry.atMs / 1000)), props.entry.origin, props.name].filter(Boolean).join(" · "),
      props.entry.target,
      props.entry.detail,
    ]
      .filter(Boolean)
      .join("\n");
  return (
    <Row
      title={`${props.entry.action} · ${props.entry.outcome}`}
      titleLines={2}
      leading={<StatusDot status={status()} />}
      description={lines()}
      margin="page"
      separator={!props.first}
      testID={`plugin-audit-${props.entry.id}`}
    />
  );
}
