// BT 设置：Tracker、做种与限速在前，连接与传输细节在后，匿名网络等少用的收起。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { t, translate } from "../../../i18n";
import { btProxyHint, PORT_STATUS_POLL_MS, portMappingSegments, portSegmentText } from "../../../shared/settings";
import { confirm, type PageHost, reasonOf, router, settingsPage, usePageHost } from "../../../shell";
import { CommitNumber, Disclosure, Row, Section } from "../../../ui";
import { SettingItem, useFocusOn } from "../../settings/app/focus";
import { useSaver } from "../../settings/host/saver";
import { ProtocolProxy } from "../../settings/host/texts";
import { ChoiceSetting, enumOptions, HostSettingsPage, NumberSetting, TextSetting, ToggleSetting } from "../../settings/services/rows";
import { saveError } from "../../settings/services/text";
import { usePoll } from "../task/poll";
import { ListSetting } from "./lists";
import { SubscriptionRow } from "./subscription";
import { durationUnits, speedUnits, suffix } from "./units";

export function BtPage(): JSX.Element {
  const host = usePageHost();
  const enabled = () => host.settings.flag("bt_enabled");
  return (
    <HostSettingsPage title={t("settingsCatBt")}>
      <Section>
        <ToggleSetting name="bt_enabled" title={t("btEnabled")} description={t("btEnabledDesc")} />
        <If when={enabled()}>
          <Row
            title={t("btGuardTab")}
            icon="shield-check"
            value={host.settings.flag("bt_guard_enabled") ? t("appBtOn") : t("btGuardModeOff")}
            onPress={() => router.push({ name: "settings", page: "btGuard" })}
            testID="bt-guard-open"
          />
        </If>
      </Section>
      <If when={enabled()}>
        <TrackerSection />
        <SeedingSection />
        <NewTaskSection />
        <ListenSection />
        <PeersSection />
        <ProxySection />
        <AdvancedSection />
      </If>
    </HostSettingsPage>
  );
}

function TrackerSection(): JSX.Element {
  const host = usePageHost();
  const subscribed = () => host.settings.flag("bt_tracker_sub_enabled");
  return (
    <Section title={t("settingsTabTracker")}>
      <ListSetting name="bt_custom_trackers" />
      <ToggleSetting name="bt_tracker_sub_enabled" title={t("btTrackerSub")} description={t("btTrackerSubDesc")} />
      <If when={subscribed()}>
        <ListSetting name="bt_tracker_sub_urls" />
        <SubscriptionRow kind="trackers" />
      </If>
    </Section>
  );
}

const THEN_ACTIONS = () => [
  { key: "stop", label: t("btSeedStopSeeding") },
  { key: "delete", label: t("btSeedDeleteTask") },
  { key: "delete_files", label: t("btSeedDeleteTaskAndFiles") },
];

/** 之后每个达到条件的任务都会自动删，先说清后果。 */
async function approveThen(host: PageHost, next: string): Promise<boolean> {
  if (next === "stop") return true;
  const withFiles = next === "delete_files";
  const answer = await confirm({
    title: t(withFiles ? "appBtSeedDeleteFilesTitle" : "appBtSeedDeleteTitle"),
    message: t(withFiles ? "appBtSeedDeleteFilesMessage" : "appBtSeedDeleteMessage", { host: host.name() }),
    actions: [{ id: "use", label: t("appBtSeedDeleteUse"), destructive: true }],
  });
  return answer !== null;
}

function SeedingSection(): JSX.Element {
  const host = usePageHost();
  const none = () => t("btSeedMaxActiveUnlimited");
  return (
    <Section title={t("settingsTabSeeding")} footer={host.settings.flag("bt_seed_enabled") ? t("appBtSeedHint") : undefined}>
      <NumberSetting name="upload_limit_bytes" title={t("uploadLimit")} description={t("uploadLimitDesc")} zero={none()} units={speedUnits()} />
      <ToggleSetting name="bt_seed_enabled" title={t("btSeedEnabled")} description={t("btSeedEnabledDesc")} />
      <If when={host.settings.flag("bt_seed_enabled")}>
        <ToggleSetting name="bt_auto_reseed" title={t("btAutoReseed")} description={t("btAutoReseedDesc")} />
        <NumberSetting name="bt_seed_max_active" title={t("btSeedMaxActive")} description={t("btSeedMaxActiveDesc")} zero={none()} />
        <NumberSetting name="bt_seed_ratio_limit" title={t("btSeedRatioLimit")} zero={none()} units={suffix(t("btSeedRatioUnit"), 2)} />
        <NumberSetting name="bt_seed_post_ratio_limit" title={t("btSeedPostRatioLimit")} zero={none()} units={suffix(t("btSeedRatioUnit"), 2)} />
        <NumberSetting name="bt_seed_time_limit_minutes" title={t("btSeedTimeLimit")} zero={none()} units={durationUnits()} />
        <NumberSetting name="bt_seed_inactive_time_limit_minutes" title={t("btSeedInactiveTimeLimit")} zero={none()} units={durationUnits()} />
        <ChoiceSetting
          name="bt_seed_limit_operator"
          title={t("btSeedConditionsOperator")}
          options={[
            { key: "or", label: t("btSeedOperatorOr") },
            { key: "and", label: t("btSeedOperatorAnd") },
          ]}
        />
        <ChoiceSetting name="bt_seed_then_action" title={t("btSeedThenAction")} options={THEN_ACTIONS()} approve={(next) => approveThen(host, next)} />
      </If>
    </Section>
  );
}

function NewTaskSection(): JSX.Element {
  return (
    <Section title={t("btNewTasksSection")}>
      <ChoiceSetting name="bt_piece_order" title={t("btPieceOrder")} description={t("btPieceOrderDesc")} options={enumOptions("bt_piece_order", "btPieceOrder")} />
      <ToggleSetting name="bt_first_last_pieces_first" title={t("btFirstLastPiecesFirstDefault")} description={t("btFirstLastPiecesFirstDefaultDesc")} />
      <ToggleSetting name="bt_selection_auto_default" title={t("btSelectionAutoDefault")} description={t("btSelectionAutoDefaultDesc")} />
    </Section>
  );
}

const MAX_PORT = 65535;

/** 端口范围的一端；越过另一端时把另一端一起带过去，范围始终有效。 */
function PortSetting(props: { name: "bt_port_start" | "bt_port_end"; title: string; hint?: string }): JSX.Element {
  const host = usePageHost();
  const saver = useSaver();
  const save = (port: number) => {
    const { name, title } = untracked(() => ({ name: props.name, title: props.title }));
    const isStart = name === "bt_port_start";
    const other = isStart ? "bt_port_end" : "bt_port_start";
    const limit = untracked(() => host.settings.number(other));
    void saver.set(name, title, port);
    if (isStart ? port > limit : port < limit) void host.settings.set(other, port);
  };
  return (
    <SettingItem id={props.name}>
      <CommitNumber
        name={props.name}
        label={props.title}
        hint={props.hint}
        min={1}
        max={MAX_PORT}
        value={host.settings.number(props.name)}
        error={saveError(host, props.name)}
        readOnly={host.data.readonly()}
        onSave={save}
        testID={`setting-${props.name}`}
      />
    </SettingItem>
  );
}

function ListenSection(): JSX.Element {
  const host = usePageHost();
  const status = usePoll(() => host.hostId, () => host.rpc.daemon.bt.portStatus(), PORT_STATUS_POLL_MS);
  const listener = () => {
    const now = status.data();
    if (now === null) return t("btListenerUnavailable");
    if (!now.running) return t("btListenerIdle");
    return now.listenPort ? t("btListenerActive", { port: now.listenPort }) : t("btListenerNoPort");
  };
  const mapping = () => {
    const now = status.data();
    // 失败的一段给出完整原因，不截断。
    return now === null ? null : portMappingSegments(now).map((segment) => portSegmentText(translate, segment)).map(({ text, full }) => full ?? text).join("\n");
  };
  return (
    <Section title={t("btSectionListen")} description={t("btSettingsRestartHint")}>
      <PortSetting name="bt_port_start" title={t("btListenPortStart")} hint={t("btListenPortDesc")} />
      <PortSetting name="bt_port_end" title={t("btListenPortEnd")} />
      <Row
        title={t("btListenerStatus")}
        description={`${listener()}\n${t("btReachabilityUnverified")}`}
        error={status.data() === null && status.error() !== null ? reasonOf(status.error(), host.name()) : null}
        testID="bt-listener"
      />
      <ToggleSetting name="bt_enable_upnp" title={t("btEnableUpnp")} description={t("btEnableUpnpDesc")} />
      <If when={host.settings.flag("bt_enable_upnp") ? mapping() : null}>
        {(text) => <Row title={t("btPortMappingStatus")} description={text()} testID="bt-mapping" />}
      </If>
    </Section>
  );
}

function PeersSection(): JSX.Element {
  return (
    <Section title={t("btSectionSources")}>
      <ToggleSetting name="bt_enable_dht" title={t("btEnableDht")} description={t("btEnableDhtDesc")} />
      <ToggleSetting name="bt_enable_lsd" title={t("btEnableLsd")} description={t("btEnableLsdDesc")} />
      <ToggleSetting name="bt_enable_webseed" title={t("btEnableWebseed")} description={t("btEnableWebseedDesc")} />
      <NumberSetting name="bt_max_connections" title={t("btMaxConnections")} description={t("btMaxConnectionsDesc")} zero={t("btSeedMaxActiveUnlimited")} />
      <NumberSetting name="bt_max_connections_per_torrent" title={t("btMaxConnectionsPerTorrent")} description={t("btMaxConnectionsPerTorrentDesc")} />
    </Section>
  );
}

/** 代理服务器在公共的「网络」页填写，这里只管 BT 走不走它。 */
export function NetworkPageRow(): JSX.Element {
  return (
    <If when={settingsPage("network") !== undefined}>
      <Row
        title={t("appBtProxyServer")}
        icon="network"
        onPress={() => router.push({ name: "settings", page: "network", focus: "proxy_mode" })}
        testID="p2p-network"
      />
    </If>
  );
}

function ProxySection(): JSX.Element {
  const host = usePageHost();
  const enabled = () => host.settings.flag("bt_proxy_enabled");
  const hint = () => {
    const key = btProxyHint(host.settings.text("bt_proxy_source"), host.settings.text("proxy_type"), host.settings.text("proxy_host"), host.settings.text("proxy_port"));
    return enabled() && key !== null ? translate(key) : undefined;
  };
  return (
    <Section title={t("proxyBtSection")} footer={hint()}>
      <ToggleSetting name="bt_proxy_enabled" title={t("btProxyEnabled")} description={t("btProxyEnabledDesc")} />
      <If when={enabled()}>
        <ChoiceSetting name="bt_proxy_source" title={t("btProxySource")} description={t("btProxySourceDesc")} options={enumOptions("bt_proxy_source", "btProxySource")} />
        <ToggleSetting name="bt_proxy_peers" title={t("btProxyPeers")} description={t("btProxyPeersDesc")} />
        <NetworkPageRow />
      </If>
      <ProtocolProxy name="proxy_protocol_bt" title={t("appBtProxyOwn")} description={`${t("appBtProxyOwnHint")}\n${t("proxyProtocolBtUrlHint")}`} />
    </Section>
  );
}

const ADVANCED = [
  "bt_enable_utp", "bt_utp_congestion", "bt_mse_mode", "bt_upload_slots", "bt_announce_all_tiers", "bt_announce_all_trackers",
  "bt_i2p_enabled", "bt_i2p_sam_host", "bt_i2p_sam_port", "bt_i2p_mixed",
] as const;

function AdvancedSection(): JSX.Element {
  const host = usePageHost();
  const open = signal(useFocusOn(...ADVANCED));
  return (
    <Disclosure title={t("appBtAdvanced")} summary={t("appBtAdvancedSummary")} open={open()} onOpenChange={(next) => open.set(next)} testID="bt-advanced">
      <View class="gap-6 pt-2">
        <Section title={t("btSectionTransport")}>
          <ChoiceSetting name="bt_mse_mode" title={t("btMseMode")} description={t("btMseModeDesc")} options={enumOptions("bt_mse_mode", "btMseMode")} />
          <ToggleSetting name="bt_enable_utp" title={t("btEnableUtp")} description={t("btEnableUtpDesc")} />
          <If when={host.settings.flag("bt_enable_utp")}>
            <ChoiceSetting name="bt_utp_congestion" title={t("btUtpCongestion")} description={t("btUtpCongestionDesc")} options={enumOptions("bt_utp_congestion", "btUtpCongestion")} />
          </If>
          <NumberSetting name="bt_upload_slots" title={t("btUploadSlots")} description={t("btUploadSlotsDesc")} zero={t("diagnosticsLogLevelAuto")} />
        </Section>
        <Section title={t("btSectionAnnounce")}>
          <ToggleSetting name="bt_announce_all_tiers" title={t("btAnnounceAllTiers")} description={t("btAnnounceAllTiersDesc")} />
          <ToggleSetting name="bt_announce_all_trackers" title={t("btAnnounceAllTrackers")} description={t("btAnnounceAllTrackersDesc")} />
        </Section>
        <Section title={t("btSectionI2p")}>
          <ToggleSetting name="bt_i2p_enabled" title={t("btI2pEnabled")} description={t("btI2pEnabledDesc")} />
          <If when={host.settings.flag("bt_i2p_enabled")}>
            <TextSetting name="bt_i2p_sam_host" title={t("btI2pSamHost")} kind="code" />
            <NumberSetting name="bt_i2p_sam_port" title={t("btI2pSamPort")} />
            <ToggleSetting name="bt_i2p_mixed" title={t("btI2pMixed")} description={t("btI2pMixedDesc")} />
          </If>
        </Section>
      </View>
    </Disclosure>
  );
}
