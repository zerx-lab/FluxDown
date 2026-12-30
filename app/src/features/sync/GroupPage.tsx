// 一组同步项：逐项开关；订阅与 Webhook 另有收到新内容时的处理、凭据与逐条开关。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { fmt, t, translate } from "../../i18n";
import type { SyncScopeItemDto } from "../../shared/protocol";
import { groupToggleState, hasCredentialsToggle, isSwitchable, RSS_SOURCES_SCOPE, settledBadge, unavailableReasonKey, WEBHOOK_ENDPOINTS_SCOPE } from "../../shared/sync";
import type { Routes } from "../../shell";
import { HostTag, OfflineNotice, router, usePageActive } from "../../shell";
import { animateNextUpdate } from "../../theme";
import { Button, EmptyState, Page, Row, Section, Skeleton } from "../../ui";
import { credentialsRisk, type PolicyRow, policyRowId, policyValue, setPolicy, toggleItems } from "./actions";
import { createEdits, type Edits, useSync } from "./data";
import { itemName, pendingTitle, separatelySynced, syncGroup, THEMES, visibleGroups } from "./labels";

/** 先列出这么多条，其余展开后显示。 */
const MEMBERS_SHOWN = 30;

export function GroupPage(props: { params: Routes["syncGroup"] }): JSX.Element {
  const active = usePageActive();
  const { host, scope, syncing } = useSync();
  scope.follow(() => active() && syncing());
  const edits = createEdits(host);
  const known = () => syncGroup(props.params.groupId);
  const group = () => {
    const tree = scope.data();
    return tree === null ? undefined : visibleGroups(tree).find(({ id }) => id === props.params.groupId);
  };
  return (
    <Page title={t(known()?.title ?? "syncScopeEntryTitle")} variant="pushed" tag={<HostTag />}>
      <OfflineNotice />
      <If when={group()} else={<Missing />}>
        {(found) => (
          <>
            <Items items={found().items.filter((item) => item.kind !== "collection")} note={known()?.note} edits={edits} />
            <Each of={found().items.filter((item) => item.kind === "collection")} key={(item) => item.key}>
              {(item) => <Collection item={item()} edits={edits} />}
            </Each>
          </>
        )}
      </If>
    </Page>
  );
}

function Missing(): JSX.Element {
  const { host, scope, syncing } = useSync();
  return (
    <If when={!syncing() || scope.data() !== null || scope.error() !== null} else={<Skeleton height={240} />}>
      <EmptyState
        icon="cloud-off"
        title={t(syncing() ? "appSyncScopeFailed" : "cloudSyncStatusDisabled")}
        message={scope.error() ?? undefined}
        actions={[
          ...(scope.error() === null
            ? []
            : [{ label: t("mobileRetry"), disabled: host.data.readonly(), onPress: () => void scope.reload() }]),
          { label: t("back"), onPress: () => router.pop() },
        ]}
      />
    </If>
  );
}

/** 开关之外要说明的：不能同步的原因，或最近一次在哪台设备上改的。 */
function detailOf(item: SyncScopeItemDto): string | undefined {
  const reason = unavailableReasonKey(item);
  if (reason !== null) return translate(reason);
  const parts: string[] = [];
  const badge = settledBadge(item);
  if (item.state === "pending") parts.push(pendingTitle(item.reason));
  else if (badge !== null) parts.push(translate(badge.labelKey));
  if (item.lastDevice) parts.push(t("syncPendingFrom", { device: item.lastDevice }));
  if (item.editedAtUnixMs) parts.push(fmt.relative(item.editedAtUnixMs / 1000));
  return parts.length > 0 ? parts.join(" · ") : undefined;
}

function ItemRow(props: { item: SyncScopeItemDto; edits: Edits }): JSX.Element {
  const sync = useSync();
  return (
    <Row
      title={itemName(props.item)}
      description={separatelySynced([props.item]) ?? detailOf(props.item)}
      toggle={{
        checked: isSwitchable(props.item) && props.edits.value(props.item.key, props.item.synced),
        onChange: () => void toggleItems(sync, props.edits, props.item.key, [props.item]),
      }}
      readOnly={sync.host.data.readonly() || !isSwitchable(props.item)}
      busy={props.edits.busy(props.item.key)}
      error={props.edits.error(props.item.key)}
      testID={`sync-item-${props.item.key}`}
    />
  );
}

function Items(props: { items: readonly SyncScopeItemDto[]; note?: Parameters<typeof t>[0]; edits: Edits }): JSX.Element {
  const sync = useSync();
  const state = () => groupToggleState(props.items);
  return (
    <If when={props.items.length > 0}>
      <If when={props.items.length > 1 && state() !== null}>
        <Section>
          <Row
            title={t("appSyncAll")}
            toggle={{
              checked: props.edits.value("all", state() === "sync"),
              onChange: () => void toggleItems(sync, props.edits, "all", props.items),
            }}
            readOnly={sync.host.data.readonly()}
            busy={props.edits.busy("all")}
            error={props.edits.error("all")}
            testID="sync-all"
          />
        </Section>
      </If>
      <Section footer={props.note === undefined ? undefined : t(props.note)}>
        <Each of={props.items} key={(item) => item.key}>
          {(item) => <ItemRow item={item()} edits={props.edits} />}
        </Each>
      </Section>
    </If>
  );
}

/** 各集合的说明与成员标题；主题只是一批设置，没有策略与凭据。 */
const COLLECTIONS = {
  [RSS_SOURCES_SCOPE]: { note: "appSyncRssNote", members: "appSyncRssMembers" },
  [WEBHOOK_ENDPOINTS_SCOPE]: { note: "appSyncWebhooksNote", members: "appSyncWebhookMembers" },
  [THEMES]: { note: undefined, members: "appSyncThemeMembers" },
} as const;

function Collection(props: { item: SyncScopeItemDto; edits: Edits }): JSX.Element {
  const { host } = useSync();
  const rss = () => props.item.key === RSS_SOURCES_SCOPE;
  const texts = () => COLLECTIONS[props.item.key as keyof typeof COLLECTIONS];
  const note = () => {
    const key = texts().note;
    return key === undefined ? undefined : t(key);
  };
  const members = () => props.item.children ?? [];
  const all = signal(false);
  const shown = () => (all() ? members() : members().slice(0, MEMBERS_SHOWN));
  return (
    <>
      <Section footer={note()}>
        <ItemRow item={props.item} edits={props.edits} />
      </Section>
      <If when={props.item.policy !== undefined}>
        <Section title={t("appSyncIncoming")}>
          <PolicyToggle item={props.item} row="incoming" title={t("syncPolicyIncomingAsk")} edits={props.edits} />
          <PolicyToggle item={props.item} row="deletes" title={t("syncPolicyDeletesKeep")} edits={props.edits} />
          <If when={rss()}>
            <PolicyToggle item={props.item} row="rssAutoDownload" title={t("syncPolicyRssAutoDownload")} edits={props.edits} />
          </If>
        </Section>
      </If>
      <If when={hasCredentialsToggle(props.item.key)}>
        <Section title={t("appSyncCredentials")} footer={credentialsRisk(props.item.key, host.name())}>
          <PolicyToggle item={props.item} row="syncCredentials" title={t("syncPolicyCredentials")} edits={props.edits} />
        </Section>
      </If>
      <If when={members().length > 0}>
        <Section title={t(texts().members, { n: members().length })}>
          <Each of={shown()} key={(member) => member.key}>
            {(member) => <ItemRow item={member()} edits={props.edits} />}
          </Each>
          <If when={shown().length < members().length}>
            <View class="items-center py-1">
              <Button
                variant="ghost"
                size="sm"
                label={t("appSyncShowRest", { n: members().length - shown().length })}
                onPress={() => {
                  animateNextUpdate();
                  all.set(true);
                }}
              />
            </View>
          </If>
        </Section>
      </If>
    </>
  );
}

/**
 * 主机按整份策略保存，所以同一集合的几个开关一次只提交一个。
 * 整组关闭时也能改：单独开着的成员仍按它处理，云端的凭据也要能清除。
 */
function PolicyToggle(props: { item: SyncScopeItemDto; row: PolicyRow; title: string; edits: Edits }): JSX.Element {
  const sync = useSync();
  const id = () => policyRowId(props.item, props.row);
  return (
    <Row
      title={props.title}
      toggle={{
        checked: policyValue(props.edits, props.item, props.row),
        onChange: (next) => void setPolicy(sync, props.edits, props.item, props.row, next),
      }}
      readOnly={sync.host.data.readonly() || !isSwitchable(props.item) || (props.edits.pending() && !props.edits.busy(id()))}
      busy={props.edits.busy(id())}
      error={props.edits.error(id())}
      testID={`sync-policy-${props.row}`}
    />
  );
}
