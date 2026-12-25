// 配置同步：总开关、状态、待处理、同步范围、与云端对齐，以及云端推送的入口。
import type { JSX } from "nsh";
import { effect, signal, View } from "nsh";
import { fmt, t, translate } from "../../i18n";
import type { SyncScopeGroupDto } from "../../shared/protocol";
import { REASON_KEYS } from "../../shared/settings";
import { groupToggleState, isSwitchable, syncPhase, syncVersionNotices } from "../../shared/sync";
import { HostTag, OfflineNotice, router, usePageActive } from "../../shell";
import { Banner, Button, EmptyState, Page, Row, Section, Skeleton, Switch } from "../../ui";
import { toggleItems, toggleSync } from "./actions";
import { createEdits, type Edits, useSync } from "./data";
import { named, separatelySynced, syncGroup, visibleGroups } from "./labels";

const CLOCK_MS = 30_000;

export function SyncPage(): JSX.Element {
  const active = usePageActive();
  const sync = useSync();
  const { data } = sync.host;
  const following = () => active() && sync.syncing();
  sync.scope.follow(following);
  sync.pending.follow(following);
  return (
    <Page title={t("cloudSyncTitle")} variant="pushed" tag={<HostTag />}>
      <If when={data.readonly() && data.agentField("session") !== undefined}>
        <OfflineNotice />
      </If>
      <If when={data.agentField("session") === undefined}>
        <Skeleton height={160} />
      </If>
      <If when={data.agentField("session") === null}>
        <SignedOut />
      </If>
      <If when={sync.signedIn()}>
        <SignedIn />
      </If>
    </Page>
  );
}

function SignedOut(): JSX.Element {
  const { data } = useSync().host;
  return (
    <>
      <EmptyState icon="cloud" title={t("appSyncSignedOut")} message={t("appSyncSignedOutMessage")} />
      <Button
        block
        label={t("accountLogin")}
        disabled={data.readonly()}
        onPress={() => router.present({ name: "signIn" })}
        testID="sync-sign-in"
      />
    </>
  );
}

function SignedIn(): JSX.Element {
  const sync = useSync();
  const edits = createEdits(sync.host);
  return (
    <>
      <StatusSection edits={edits} />
      <If when={sync.syncing()}>
        <Notices />
        <PendingSection />
        <ScopeSection edits={edits} />
        <AlignSection />
      </If>
      <Section title={t("pushTabCloud")}>
        <Row
          title={t("pushNavTitle")}
          description={t("appSyncPushEntry")}
          icon="bell-ring"
          value={t(sync.host.data.agentField("cloudNotify")?.reporting ? "mobileNotifReadoutOn" : "mobileNotifReadoutOff")}
          onPress={() => router.push({ name: "cloudPush" })}
          testID="sync-push"
        />
      </Section>
    </>
  );
}

function StatusSection(props: { edits: Edits }): JSX.Element {
  const active = usePageActive();
  const sync = useSync();
  const { data, rpc } = sync.host;
  const now = signal(Date.now());
  effect(() => {
    if (!active()) return;
    now.set(Date.now());
    const timer = setInterval(() => now.set(Date.now()), CLOCK_MS);
    return () => clearInterval(timer);
  });
  const enabled = () => props.edits.value("enabled", sync.status().enabled);
  const phase = () => syncPhase(sync.status());
  const broken = () => phase() === "halted" || phase() === "error";
  const status = () => {
    switch (phase()) {
      case "off":
        return undefined;
      case "halted":
        return t("appSyncHalted");
      case "error":
        return t("appSyncFailed");
      case "connecting":
        return t("cloudSyncStatusConnecting");
      case "syncing":
        return t("cloudSyncStatusSyncing");
      case "synced":
        return t("cloudSyncStatusSynced");
    }
  };
  const last = () => {
    const at = sync.status().lastSyncedAtUnixMs;
    return at ? t("appSyncLast", { time: fmt.relative(at / 1000, now() / 1000) }) : t("appSyncNever");
  };
  const reason = () => translate(REASON_KEYS[sync.status().lastErrorReason ?? "unknown"] ?? "cloudSyncErrorGeneric");
  const syncNow = () => void props.edits.run("now", () => rpc.agent.sync.now());

  return (
    <>
      <If when={sync.syncing() && broken()}>
        <Banner
          tone={phase() === "halted" ? "error" : "warning"}
          title={t(phase() === "halted" ? "appSyncHalted" : "appSyncFailed")}
          message={reason()}
          detail={sync.status().lastError ?? undefined}
          actions={[{ label: t("mobileRetry"), icon: "refresh-cw", busy: props.edits.busy("now"), disabled: data.readonly(), onPress: syncNow }]}
        />
      </If>
      <Section footer={enabled() ? undefined : t("appSyncWhat")}>
        <Row
          title={t("appSyncSwitch", { host: sync.host.name() })}
          description={enabled() ? status() : t("cloudSyncStatusDisabled")}
          toggle={{ checked: enabled(), onChange: (next) => void toggleSync(sync, props.edits, next) }}
          readOnly={data.readonly()}
          busy={props.edits.busy("enabled")}
          error={props.edits.error("enabled")}
          testID="sync-enabled"
        />
        <If when={sync.syncing()}>
          <Row
            title={t("cloudSyncNow")}
            description={last()}
            accessory="none"
            tone="primary"
            readOnly={data.readonly()}
            busy={props.edits.busy("now")}
            error={broken() ? null : props.edits.error("now")}
            onPress={syncNow}
            testID="sync-now"
          />
        </If>
      </Section>
    </>
  );
}

/** 各设备版本不一致时，新增的同步项只在新版本之间生效。 */
function Notices(): JSX.Element {
  const sync = useSync();
  return (
    <Each of={syncVersionNotices(translate, sync.status())} key="index">
      {(notice) => <Banner tone="info" title={notice().title} message={notice().desc} />}
    </Each>
  );
}

function PendingSection(): JSX.Element {
  const { pending } = useSync();
  const count = () => named(pending.data() ?? []).shown.length;
  return (
    <If when={count() > 0}>
      <Section>
        <Row
          title={t("syncPendingTitle")}
          description={t("appSyncPendingHint")}
          icon="inbox"
          value={String(count())}
          onPress={() => router.push({ name: "syncPending" })}
          testID="sync-pending"
        />
      </Section>
    </If>
  );
}

function ScopeSection(props: { edits: Edits }): JSX.Element {
  const { scope } = useSync();
  const groups = () => {
    const tree = scope.data();
    return tree === null ? null : visibleGroups(tree);
  };
  return (
    <Section title={t("syncScopeEntryTitle")} description={t("appSyncScopeHint")} testID="sync-scope">
      <If when={groups()} else={<ScopeMissing />}>
        {(list) => (
          <Each of={list()} key={(group) => group.id}>
            {(group) => <GroupRow group={group()} edits={props.edits} />}
          </Each>
        )}
      </If>
    </Section>
  );
}

function ScopeMissing(): JSX.Element {
  const { host, scope } = useSync();
  return (
    <If
      when={scope.error()}
      else={
        <View class="p-4">
          <Skeleton height={120} />
        </View>
      }
    >
      {(error) => (
        <Row
          title={t("appSyncScopeFailed")}
          error={error()}
          trailing={<Button size="sm" variant="ghost" label={t("mobileRetry")} disabled={host.data.readonly()} onPress={() => void scope.reload()} />}
        />
      )}
    </If>
  );
}

function GroupRow(props: { group: SyncScopeGroupDto; edits: Edits }): JSX.Element {
  const sync = useSync();
  const title = () => {
    const known = syncGroup(props.group.id);
    return known === undefined ? props.group.id : t(known.title);
  };
  const row = () => `group:${props.group.id}`;
  const state = () => groupToggleState(props.group.items);
  const summary = () => {
    switch (state()) {
      case "sync":
        return undefined;
      case "local":
        return separatelySynced(props.group.items) ?? t("syncStateLocal");
      case "mixed": {
        const items = props.group.items.filter(isSwitchable);
        return t("appSyncPart", { n: items.filter((item) => item.synced).length, total: items.length });
      }
      case null:
        return t("syncStateUnsupported");
    }
  };
  return (
    <Row
      title={title()}
      description={summary()}
      icon={syncGroup(props.group.id)?.icon}
      accessory="none"
      error={props.edits.error(row())}
      onPress={() => router.push({ name: "syncGroup", groupId: props.group.id })}
      control={
        <Switch
          checked={props.edits.value(row(), state() === "sync")}
          disabled={sync.host.data.readonly() || state() === null || props.edits.busy(row())}
          accessibilityLabel={t("appSyncGroupSwitch", { name: title() })}
          onChange={() => void toggleItems(sync, props.edits, row(), props.group.items)}
          testID={`sync-group-${props.group.id}`}
        />
      }
      testID={`sync-open-${props.group.id}`}
    />
  );
}

/** 整体对齐只在换了设备、误改之后才用，先给清单再执行。 */
function AlignSection(): JSX.Element {
  const { data } = useSync().host;
  return (
    <Section title={t("appSyncAlign")} footer={t("appSyncAlignHint")}>
      <Row
        title={t("syncOverwriteCloud")}
        icon="cloud-upload"
        readOnly={data.readonly()}
        onPress={() => router.present({ name: "syncBulk", mode: "overwriteCloud" })}
        testID="sync-overwrite"
      />
      <Row
        title={t("syncRestoreFromCloud")}
        icon="cloud-download"
        readOnly={data.readonly()}
        onPress={() => router.present({ name: "syncBulk", mode: "restoreFromCloud" })}
        testID="sync-restore"
      />
      <Row title={t("syncHistory")} icon="history" onPress={() => router.push({ name: "syncHistory" })} testID="sync-history" />
    </Section>
  );
}
