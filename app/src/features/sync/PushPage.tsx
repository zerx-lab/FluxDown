// 云端推送：这台主机是否上报、上报什么，以及账号共用的通知渠道、额度与投递记录。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t, translate } from "../../i18n";
import type { CloudNotifyOverviewDto } from "../../shared/protocol";
import { REASON_KEYS } from "../../shared/settings";
import {
  addDisabledReason,
  addOptions,
  buildChannelCards,
  type ChannelCardModel,
  emailTargetLine,
  formatShortTime,
  quotaStatus,
  testTargets,
  type UsageMeter,
} from "../../shared/webhooks";
import { HostTag, OfflineNotice, router, toast, usePageActive, usePageHost } from "../../shell";
import { Banner, Button, EmptyState, type IconName, Page, Row, Section, Skeleton, Switch } from "../../ui";
import { createEdits, type Edits, useSync } from "./data";
import { overview, pushErrorText, pushState, sendTest, sentFields, setPrivacy, setReporting } from "./push";

const KIND_ICONS: Readonly<Record<string, IconName>> = { email: "at-sign", telegram: "send" };

export function PushPage(): JSX.Element {
  const active = usePageActive();
  const { host, signedIn } = useSync();
  const { data } = host;
  const refreshing = signal(false);
  const gone = createEdits(host).gone;
  const ready = () => signedIn() && !data.readonly();
  // 主机缓存 30 秒内的概览，过期才向云端取；结果随快照推送回来，失败原因也在快照里。
  effect(() => {
    if (active() && ready()) untracked(() => void host.rpc.agent.cloudNotify.get().catch(() => null));
  });
  const refresh = async () => {
    if (untracked(refreshing)) return;
    refreshing.set(true);
    try {
      await host.rpc.agent.cloudNotify.refresh();
    } catch (error) {
      if (!gone()) toast.show({ tone: "error", text: pushErrorText(host)(error) });
    } finally {
      refreshing.set(false);
    }
  };
  return (
    <Page
      title={t("pushNavTitle")}
      variant="pushed"
      tag={<HostTag />}
      refreshing={refreshing()}
      onRefresh={ready() ? () => void refresh() : undefined}
    >
      <If when={data.readonly() && data.agentField("session") !== undefined}>
        <OfflineNotice />
      </If>
      <If when={data.agentField("session") === undefined}>
        <Skeleton height={160} />
      </If>
      <If when={data.agentField("session") === null}>
        <EmptyState icon="bell-ring" title={t("cloudNotifySignedOutTitle")} message={t("appPushSignedOutMessage")} />
        <Button
          block
          label={t("accountLogin")}
          disabled={data.readonly()}
          onPress={() => router.present({ name: "signIn" })}
          testID="push-sign-in"
        />
      </If>
      <If when={signedIn()}>
        <Content refresh={() => void refresh()} refreshing={refreshing()} />
      </If>
    </Page>
  );
}

function Content(props: { refresh: () => void; refreshing: boolean }): JSX.Element {
  const host = usePageHost();
  const edits = createEdits(host, { describe: pushErrorText(host) });
  const closed = () => pushState(host).catalog?.length === 0;
  const failed = () => {
    const reason = pushState(host).lastErrorReason;
    return reason ? translate(REASON_KEYS[reason] ?? "cloudNotifyErrorOffline") : null;
  };
  return (
    <>
      <If when={closed()}>
        <Banner tone="info" title={t("appPushClosed")} message={t("appPushClosedMessage")} />
      </If>
      <If when={!closed() && overview(host)?.enabled === false}>
        <Banner tone="info" title={t("cloudNotifyPlanDisabled")} message={t("appPushPlanMessage")} />
      </If>
      <If when={closed() ? null : failed()}>
        {(reason) => (
          <Banner
            tone="warning"
            title={t(overview(host) === null ? "appPushLoadFailed" : "appPushStale")}
            message={reason()}
            actions={[{ label: t("mobileRetry"), busy: props.refreshing, disabled: host.data.readonly(), onPress: props.refresh }]}
          />
        )}
      </If>
      <ReportingSection edits={edits} />
      <If when={!closed()}>
        <If when={overview(host)} else={<If when={failed() === null}><Skeleton height={160} /></If>}>
          {(cloud) => (
            <>
              <ChannelsSection cloud={cloud()} edits={edits} />
              <If when={cloud().enabled}>
                <UsageSection cloud={cloud()} />
              </If>
            </>
          )}
        </If>
      </If>
    </>
  );
}

function ReportingSection(props: { edits: Edits }): JSX.Element {
  const host = usePageHost();
  const reporting = () => props.edits.value("reporting", pushState(host).reporting);
  const url = () => props.edits.value("includeUrl", pushState(host).includeUrl);
  const saveDir = () => props.edits.value("includeSaveDir", pushState(host).includeSaveDir);
  // 套餐不含或云端关闭时不能新开，但开着的随时可以关。
  const available = () => overview(host)?.enabled === true && (pushState(host).catalog?.length ?? 0) > 0;
  const privacyBusy = () => props.edits.busy("includeUrl") || props.edits.busy("includeSaveDir");
  return (
    <>
      <Section footer={t("appPushReportHint")}>
        <Row
          title={t("appPushReport", { host: host.name() })}
          description={reporting() ? t("cloudNotifyPrivacySummary", { fields: sentFields(url(), saveDir()) }) : t("appPushReportOff")}
          toggle={{ checked: reporting(), onChange: (next) => void setReporting(host, props.edits, next) }}
          readOnly={host.data.readonly() || (!reporting() && !available())}
          busy={props.edits.busy("reporting")}
          error={props.edits.error("reporting")}
          testID="push-reporting"
        />
      </Section>
      <Section title={t("cloudNotifyPrivacyTitle")} footer={t("cloudNotifyPrivacyDesc")}>
        <Row
          title={t("cloudNotifyIncludeUrl")}
          toggle={{ checked: url(), onChange: (next) => void setPrivacy(host, props.edits, "includeUrl", next) }}
          readOnly={host.data.readonly() || (privacyBusy() && !props.edits.busy("includeUrl"))}
          busy={props.edits.busy("includeUrl")}
          error={props.edits.error("includeUrl")}
          testID="push-include-url"
        />
        <Row
          title={t("cloudNotifyIncludeSaveDir")}
          toggle={{ checked: saveDir(), onChange: (next) => void setPrivacy(host, props.edits, "includeSaveDir", next) }}
          readOnly={host.data.readonly() || (privacyBusy() && !props.edits.busy("includeSaveDir"))}
          busy={props.edits.busy("includeSaveDir")}
          error={props.edits.error("includeSaveDir")}
          testID="push-include-save-dir"
        />
      </Section>
    </>
  );
}

function ChannelsSection(props: { cloud: CloudNotifyOverviewDto; edits: Edits }): JSX.Element {
  const host = usePageHost();
  const catalog = () => pushState(host).catalog ?? [];
  const cards = () => buildChannelCards(props.cloud, catalog());
  const blocked = () => addDisabledReason(props.cloud.enabled, props.cloud.channels.length, props.cloud.maxChannels);
  const footer = () => {
    if (blocked() === "limitReached") return t("appPushChannelLimit", { n: props.cloud.maxChannels });
    return blocked() === null && cards().length === 0 ? t("cloudNotifyChannelsEmptyDesc") : undefined;
  };
  const targets = () =>
    props.cloud.enabled ? testTargets(cards().filter(({ state }) => state !== "unavailable").map(({ channel }) => channel)) : [];

  const testAll = async () => {
    const channels = untracked(targets);
    const results = await Promise.all(channels.map((channel) => props.edits.run(channel.id, () => sendTest(host, channel))));
    if (!results.every(Boolean)) return;
    Haptics.notification("success");
    toast.show({ tone: "success", text: t("cloudNotifyTestOk") });
  };

  return (
    <Section title={t("cloudNotifyChannelsTitle")} description={t("cloudNotifyChannelsDesc")} footer={footer()}>
      <Each of={cards()} key={({ channel }) => channel.id}>
        {(card) => <ChannelRow card={card()} edits={props.edits} />}
      </Each>
      <If when={blocked() === null}>
        <Each of={addOptions(catalog())} key={({ meta }) => meta.kind}>
          {(option) => (
            <Row
              title={t("appPushAdd", { kind: translate(option().meta.nameKey) })}
              description={option().available ? undefined : t("cloudNotifyStatusUnavailable")}
              icon="plus"
              tone="primary"
              accessory="none"
              readOnly={host.data.readonly() || !option().available}
              onPress={() =>
                router.present(option().meta.kind === "telegram" ? { name: "pushTelegram" } : { name: "pushChannel", kind: option().meta.kind, channelId: null })
              }
              testID={`push-add-${option().meta.kind}`}
            />
          )}
        </Each>
      </If>
      <If when={targets().length > 0}>
        <Row
          title={t("cloudNotifyLogSendTest")}
          description={t("cloudNotifyLogSendTestHint")}
          icon="bell-ring"
          accessory="none"
          readOnly={host.data.readonly()}
          busy={targets().some(({ id }) => props.edits.busy(id))}
          onPress={() => void testAll()}
          testID="push-test"
        />
      </If>
    </Section>
  );
}

function ChannelRow(props: { card: ChannelCardModel; edits: Edits }): JSX.Element {
  const host = usePageHost();
  const channel = () => props.card.channel;
  const target = () => {
    const line = emailTargetLine(channel());
    return line.key === null ? line.text : translate(line.key, line.params);
  };
  const state = () => {
    switch (props.card.state) {
      case "connected":
        return null;
      case "paused":
        return t("cloudNotifyStatusPaused");
      case "failing":
        return t("cloudNotifyStatusFailing");
      case "unavailable":
        return t("cloudNotifyStatusUnavailable");
    }
  };
  const failure = () => {
    const { lastError } = channel();
    return props.card.state === "failing" && lastError ? t("cloudNotifyLastError", { error: lastError }) : null;
  };
  const enabled = () => props.edits.value(`${channel().id}:enabled`, channel().enabled);
  const toggle = (next: boolean) =>
    void props.edits.set(`${channel().id}:enabled`, next, () =>
      host.rpc.agent.cloudNotify.updateChannel({ id: channel().id, enabled: next }),
    );
  return (
    <Row
      title={channel().name}
      description={[target(), state()].filter(Boolean).join(" · ")}
      icon={KIND_ICONS[channel().kind] ?? "bell"}
      accessory="none"
      error={props.edits.error(`${channel().id}:enabled`) ?? props.edits.error(channel().id) ?? failure()}
      onPress={() => router.present({ name: "pushChannel", kind: channel().kind, channelId: channel().id })}
      control={
        <Switch
          checked={enabled()}
          disabled={host.data.readonly() || props.edits.busy(`${channel().id}:enabled`)}
          accessibilityLabel={t("appPushChannelSwitch", { name: channel().name })}
          onChange={toggle}
          testID={`push-toggle-${channel().id}`}
        />
      }
      testID={`push-channel-${channel().id}`}
    />
  );
}

function UsageSection(props: { cloud: CloudNotifyOverviewDto }): JSX.Element {
  const quota = () => quotaStatus(props.cloud.usage);
  const amount = (meter: UsageMeter) => (meter.unlimited ? t("cloudNotifyUsageUnlimited") : `${meter.used} / ${meter.limit}`);
  return (
    <>
      <If when={quota().exhausted}>
        <Banner tone="warning" title={t("cloudNotifyQuotaExhausted", { time: formatShortTime(quota().recoverAt) })} />
      </If>
      <Section>
        <Row title={t("appPushToday")} value={amount(quota().daily)} />
        <Row title={t("appPushMonth")} value={amount(quota().monthly)} />
        <Row
          title={t("cloudNotifyLogTitle")}
          description={t("cloudNotifyLogSubtitle")}
          icon="history"
          onPress={() => router.push({ name: "pushLog" })}
          testID="push-log"
        />
      </Section>
    </>
  );
}
