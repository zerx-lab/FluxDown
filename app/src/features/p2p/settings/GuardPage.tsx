// 防吸血设置：先说现在有没有在起作用、今天做了什么，再是规则与处置。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { fmt, t } from "../../../i18n";
import { byteUnit } from "../../../shared/files";
import type { BtGuardStateDto } from "../../../shared/protocol";
import { cloudStatusKind, CLIENT_RULES_KEY, parseClientRules, reportSwitchDisabled } from "../../../shared/settings";
import { confirm, type PageHost, reasonOf, router, usePageHost } from "../../../shell";
import { Banner, Disclosure, Row, Section, Text } from "../../../ui";
import { SettingItem, useFocusOn } from "../../settings/app/focus";
import { ChoiceSetting, enumOptions, HostSettingsPage, NumberSetting, ToggleSetting } from "../../settings/services/rows";
import { saveError } from "../../settings/services/text";
import { accountId, createEdits, type Edits } from "../../sync/data";
import { type Poll, usePoll } from "../task/poll";
import { ListSetting } from "./lists";
import { suffix } from "./units";

const STATE_POLL_MS = 5000;

const off = (host: PageHost): boolean => !host.settings.flag("bt_guard_enabled");

export function GuardPage(): JSX.Element {
  const host = usePageHost();
  const state = usePoll(() => host.hostId, () => host.rpc.daemon.bt.guard.state(), STATE_POLL_MS);
  const edits = createEdits(host, { describe: (error) => reasonOf(error, host.name()) });
  return (
    <HostSettingsPage title={t("btGuardTab")}>
      <StatusSection state={state} />
      <If when={!off(host)}>
        <RulesSection />
        <CloudSection state={state} edits={edits} />
        <FilterSection state={state} edits={edits} />
        <TuningSection />
      </If>
      <ReportSection />
    </HostSettingsPage>
  );
}

function StatusSection(props: { state: Poll<BtGuardStateDto> }): JSX.Element {
  const host = usePageHost();
  const data = () => props.state.data();
  const status = () => {
    if (off(host)) return t("btGuardStatusDisabled");
    const now = data();
    if (now === null) return t("btGuardLoading");
    return now.sessionActive ? t("btGuardSessionOn") : t("btGuardSessionOff");
  };
  return (
    <>
      <If when={props.state.error() !== null && !host.data.readonly()}>
        <Banner tone="warning" title={t("btGuardLoadFailed")} message={reasonOf(props.state.error(), host.name())} actions={[{ label: t("mobileRetry"), onPress: () => props.state.refresh() }]} />
      </If>
      <Section footer={status()}>
        <ToggleSetting name="bt_guard_enabled" title={t("btGuardEnabled")} description={t("btGuardEnabledDesc")} />
      </Section>
      <Section title={t("btGuardSectionStats")}>
        <If when={data()}>
          {(now) => (
            <>
              <Row title={t("btGuardStatObserved")} value={String(now().stats.todayObserved)} />
              <Row title={t("btGuardStatEnforced")} value={String(now().stats.todayEnforced)} />
              <Row title={t("btGuardStatBlocked")} value={String(now().stats.todayBlockedConnections)} />
              <Row title={t("btGuardStatRefusedBytes")} value={fmt.bytes(now().stats.todayRefusedBytes)} />
            </>
          )}
        </If>
        <Row
          title={t("btGuardTabBans")}
          description={data() === null ? undefined : t("btGuardCountsSummary", { ...data()?.counts })}
          icon="ban"
          onPress={() => router.push({ name: "guardBans" })}
          testID="guard-bans-open"
        />
        <Row title={t("btGuardTabEvents")} icon="history" onPress={() => router.push({ name: "guardEvents" })} testID="guard-events-open" />
      </Section>
    </>
  );
}

function RulesSection(): JSX.Element {
  const host = usePageHost();
  const modes = () => enumOptions("bt_guard_rule_excessive", "btGuardMode");
  const rules = () => parseClientRules(host.settings.text(CLIENT_RULES_KEY)).length;
  return (
    <Section title={t("btGuardSectionRules")} description={t("btGuardSectionRulesDesc")}>
      <SettingItem id={CLIENT_RULES_KEY}>
        <Row
          title={t("btGuardClientRules")}
          description={t("btGuardClientRulesDesc")}
          value={rules() === 0 ? t("appBtListEmpty") : t("appBtListCount", { n: rules() })}
          onPress={() => router.push({ name: "guardClientRules" })}
          testID="setting-bt_guard_client_rules"
        />
      </SettingItem>
      <ChoiceSetting name="bt_guard_rule_excessive" title={t("btGuardRuleExcessive")} description={t("btGuardRuleExcessiveDesc")} options={modes()} />
      <ChoiceSetting name="bt_guard_rule_rerequest" title={t("btGuardRuleRerequest")} description={t("btGuardRuleRerequestDesc")} options={modes()} />
      <ChoiceSetting name="bt_guard_rule_rewind" title={t("btGuardRuleRewind")} description={t("btGuardRuleRewindDesc")} options={modes()} />
      <ChoiceSetting name="bt_guard_rule_lag" title={t("btGuardRuleLag")} description={t("btGuardRuleLagDesc")} options={modes()} />
      <ChoiceSetting name="bt_guard_rule_fingerprint" title={t("btGuardRuleFingerprint")} description={t("btGuardRuleFingerprintDesc")} options={modes()} />
    </Section>
  );
}

function CloudSection(props: { state: Poll<BtGuardStateDto>; edits: Edits }): JSX.Element {
  const host = usePageHost();
  const enabled = () => host.settings.flag("bt_guard_cloud_enabled");
  const cloud = () => props.state.data()?.cloud;
  const problem = () => {
    const now = cloud();
    if (now === undefined) return null;
    switch (cloudStatusKind(now, enabled())) {
      case "stale":
        return t("btGuardCloudStale");
      case "rejected":
        return t("btGuardCloudRejected", { reason: now.rejectedReason ?? "" });
      case "error":
        return t("btGuardCloudLastError", { error: now.lastError ?? "" });
      default:
        return null;
    }
  };
  const summary = () => {
    const now = cloud();
    if (now === undefined) return t("btGuardLoading");
    if (now.sequence === 0) return t("btGuardCloudNone");
    return [
      t("btGuardCloudEntries", { entries: now.entries, rules: now.clientRules }),
      now.updatedAt > 0 ? t("btGuardCloudUpdatedAt", { time: fmt.relative(now.updatedAt) }) : "",
      now.expiresAt > 0 ? t("btGuardCloudExpiresAt", { time: fmt.dateTime(now.expiresAt) }) : "",
    ]
      .filter((part) => part !== "")
      .join("\n");
  };
  const refresh = async () => {
    await props.edits.run("cloud", () => host.rpc.daemon.bt.guard.cloudRefresh());
    props.state.refresh();
  };
  const sources = () => (cloud()?.attribution ?? []).join("\n");
  return (
    <Section title={t("btGuardSectionCloud")} footer={enabled() && sources() !== "" ? `${t("btGuardCloudAttribution")}\n${sources()}` : undefined}>
      <ToggleSetting name="bt_guard_cloud_enabled" title={t("btGuardCloudEnabled")} description={t("btGuardCloudEnabledDesc")} />
      <If when={enabled()}>
        <ChoiceSetting name="bt_guard_cloud_mode" title={t("btGuardCloudMode")} options={enumOptions("bt_guard_cloud_mode", "btGuardMode")} />
        <Row
          title={t("btGuardFilterRefresh")}
          description={summary()}
          icon="refresh-cw"
          accessory="none"
          busy={props.edits.busy("cloud")}
          error={props.edits.error("cloud") ?? problem()}
          readOnly={host.data.readonly()}
          onPress={() => void refresh()}
          testID="guard-cloud-refresh"
        />
      </If>
    </Section>
  );
}

function FilterSection(props: { state: Poll<BtGuardStateDto>; edits: Edits }): JSX.Element {
  const host = usePageHost();
  const sources = () => props.state.data()?.filterSources ?? [];
  const refresh = async () => {
    await props.edits.run("filter", () => host.rpc.daemon.bt.guard.filterSourcesRefresh());
    props.state.refresh();
  };
  return (
    <Section title={t("btGuardSectionFilter")}>
      <ListSetting name="bt_guard_filter_urls" />
      <Each of={sources()} key={(source) => source.url}>
        {(source) => (
          <Row
            title={source().url}
            titleLines={2}
            description={`${t("btGuardFilterEntries", { n: source().entries })} · ${source().updatedAt > 0 ? t("btGuardFilterUpdatedAt", { time: fmt.relative(source().updatedAt) }) : t("btGuardFilterNeverUpdated")}`}
            error={source().ok ? null : t("btGuardFilterFailed", { error: source().error ?? "" })}
          />
        )}
      </Each>
      <If when={host.settings.text("bt_guard_filter_urls").trim() !== ""}>
        <Row
          title={t("btGuardFilterRefresh")}
          icon="refresh-cw"
          accessory="none"
          busy={props.edits.busy("filter")}
          error={props.edits.error("filter")}
          readOnly={host.data.readonly()}
          onPress={() => void refresh()}
          testID="guard-filter-refresh"
        />
      </If>
    </Section>
  );
}

const TUNING = [
  "bt_guard_excess_ratio_pct", "bt_guard_min_torrent_mib", "bt_guard_rewind_tolerance_pct", "bt_guard_ipv6_prefix", "bt_guard_throttle_kib",
  "bt_guard_ban_base_hours", "bt_guard_ban_max_days", "bt_guard_downloading_max_action", "bt_guard_skip_private", "bt_guard_skip_lan",
] as const;

function TuningSection(): JSX.Element {
  const open = signal(useFocusOn(...TUNING));
  const percent = () => suffix(t("btGuardUnitPercent"));
  return (
    <Disclosure title={t("appGuardTuning")} summary={t("appGuardTuningSummary")} open={open()} onOpenChange={(next) => open.set(next)} testID="guard-tuning">
      <View class="gap-6 pt-2">
        <Section title={t("btGuardSectionActions")}>
          <ChoiceSetting
            name="bt_guard_downloading_max_action"
            title={t("btGuardDownloadingMaxAction")}
            description={t("btGuardDownloadingMaxActionDesc")}
            options={enumOptions("bt_guard_downloading_max_action", "btGuardDownloadingAction")}
          />
          <NumberSetting name="bt_guard_throttle_kib" title={t("btGuardThrottleKib")} description={t("btGuardThrottleKibDesc")} units={suffix(`${byteUnit(1)}/s`)} />
          <NumberSetting name="bt_guard_ban_base_hours" title={t("btGuardBanBaseHours")} description={t("btGuardBanBaseHoursDesc")} units={suffix(t("timeUnitHours"))} />
          <NumberSetting name="bt_guard_ban_max_days" title={t("btGuardBanMaxDays")} units={suffix(t("timeUnitDays"))} />
        </Section>
        <Section title={t("btGuardSectionThresholds")}>
          <NumberSetting name="bt_guard_excess_ratio_pct" title={t("btGuardExcessRatio")} description={t("btGuardExcessRatioDesc")} units={percent()} />
          <NumberSetting name="bt_guard_min_torrent_mib" title={t("btGuardMinTorrent")} description={t("btGuardMinTorrentDesc")} units={suffix(byteUnit(2))} zero="0" />
          <NumberSetting name="bt_guard_rewind_tolerance_pct" title={t("btGuardRewindTolerance")} description={t("btGuardRewindToleranceDesc")} units={percent()} zero="0" />
          <NumberSetting name="bt_guard_ipv6_prefix" title={t("btGuardIpv6Prefix")} description={t("btGuardIpv6PrefixDesc")} />
        </Section>
        <Section title={t("btGuardSectionExemptions")}>
          <ToggleSetting name="bt_guard_skip_private" title={t("btGuardSkipPrivate")} description={t("btGuardSkipPrivateDesc")} />
          <ToggleSetting name="bt_guard_skip_lan" title={t("btGuardSkipLan")} description={t("btGuardSkipLanDesc")} />
        </Section>
      </View>
    </Disclosure>
  );
}

const REPORT_KEY = "bt_guard_report_enabled";

/** 默认关；打开前列出会上报与绝不上报的内容，明确同意才写入。已开启的随时能关。 */
function ReportSection(): JSX.Element {
  const host = usePageHost();
  const enabled = () => host.settings.flag(REPORT_KEY);
  const change = async (next: boolean) => {
    if (next) {
      const answer = await confirm({
        title: t("btGuardReportConsentTitle"),
        message: t("btGuardReportConsentBody"),
        actions: [{ id: "agree", label: t("btGuardReportConsentConfirm") }],
      });
      if (answer === null) return;
    }
    await host.settings.set(REPORT_KEY, next);
  };
  return (
    <Section title={t("btGuardSectionReport")}>
      <SettingItem id={REPORT_KEY}>
        <Row
          title={t("btGuardReportEnabled")}
          description={t("btGuardReportEnabledDesc")}
          toggle={{ checked: enabled(), onChange: (next) => void change(next) }}
          error={saveError(host, REPORT_KEY)}
          readOnly={host.data.readonly() || reportSwitchDisabled({ enabled: enabled(), loggedIn: accountId(host) !== null, guardDisabled: off(host) })}
          testID={`setting-${REPORT_KEY}`}
        />
      </SettingItem>
      <If when={accountId(host) === null}>
        <Row title={t("accountLogin")} description={t("btGuardReportLoginRequired")} icon="log-in" onPress={() => router.present({ name: "signIn" })} testID="guard-sign-in" />
      </If>
      <View class="gap-1 px-4 py-3">
        <Text variant="meta" weight="medium">{t("btGuardReportContentsTitle")}</Text>
        <Text variant="meta" tone="muted">{t("btGuardReportContents")}</Text>
      </View>
    </Section>
  );
}
