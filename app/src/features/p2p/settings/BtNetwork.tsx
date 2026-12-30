// BitTorrent 的连接细节：端口与传输、Tracker 与节点、I2P，各是一个子页。
import type { JSX } from "nsh";
import { untracked } from "nsh";
import { t, translate } from "../../../i18n";
import { PORT_STATUS_POLL_MS, portMappingSegments, portSegmentText } from "../../../shared/settings";
import { reasonOf, usePageHost } from "../../../shell";
import { CommitNumber, Row, Section } from "../../../ui";
import { SettingItem } from "../../settings/app/focus";
import { useSaver } from "../../settings/host/saver";
import { ChoiceSetting, enumOptions, HostSettingsPage, NumberSetting, TextSetting, ToggleSetting } from "../../settings/services/rows";
import { saveError } from "../../settings/services/text";
import { usePoll } from "../task/poll";
import { ListSetting } from "./lists";
import { SubscriptionRow } from "./subscription";

export function BtPortPage(): JSX.Element {
  const host = usePageHost();
  return (
    <HostSettingsPage title={t("setSubBtPort")}>
      <PortSection />
      <Section title={t("setSecTransport")}>
        <ChoiceSetting name="bt_mse_mode" title={t("setBtMseMode")} options={enumOptions("bt_mse_mode", "btMseMode")} />
        <ToggleSetting name="bt_enable_utp" title={t("setBtEnableUtp")} description={t("setBtEnableUtpDesc")} />
        <ChoiceSetting
          name="bt_utp_congestion"
          title={t("setBtUtpCongestion")}
          description={host.settings.flag("bt_enable_utp") ? t("setBtUtpCongestionHelp") : t("setNeedsOn", { name: t("setBtEnableUtp") })}
          options={enumOptions("bt_utp_congestion", "btUtpCongestion")}
          disabled={!host.settings.flag("bt_enable_utp")}
        />
      </Section>
      <Section title={t("setSecConnections")}>
        <NumberSetting name="bt_max_connections" title={t("setBtMaxConnections")} description={t("setBtMaxConnectionsDesc")} zero={t("setValueUnlimited")} />
        <NumberSetting name="bt_max_connections_per_torrent" title={t("setBtMaxConnectionsPerTorrent")} />
        <NumberSetting name="bt_upload_slots" title={t("setBtUploadSlots")} description={t("setBtUploadSlotsDesc")} zero={t("diagnosticsLogLevelAuto")} />
      </Section>
    </HostSettingsPage>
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

function PortSection(): JSX.Element {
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
    <Section title={t("setSecPort")} description={t("setSecPortDesc")}>
      <PortSetting name="bt_port_start" title={t("setBtListenPortStart")} />
      <PortSetting name="bt_port_end" title={t("setBtListenPortEnd")} hint={t("setBtListenPortEndDesc")} />
      <Row
        title={t("setBtListenerStatus")}
        description={`${listener()}\n${t("btReachabilityUnverified")}`}
        error={status.data() === null && status.error() !== null ? reasonOf(status.error(), host.name()) : null}
        testID="bt-listener"
      />
      <ToggleSetting name="bt_enable_upnp" title={t("setBtEnableUpnp")} description={t("setBtEnableUpnpDesc")} />
      <If when={host.settings.flag("bt_enable_upnp") ? mapping() : null}>
        {(text) => <Row title={t("setBtPortMappingStatus")} description={text()} testID="bt-mapping" />}
      </If>
    </Section>
  );
}

export function BtPeersPage(): JSX.Element {
  const host = usePageHost();
  return (
    <HostSettingsPage title={t("setSubBtPeers")}>
      <Section title={t("setSecTracker")}>
        <ListSetting name="bt_custom_trackers" />
        <ToggleSetting name="bt_tracker_sub_enabled" title={t("setBtTrackerSub")} description={t("setBtTrackerSubDesc")} />
        <If when={host.settings.flag("bt_tracker_sub_enabled")}>
          <ListSetting name="bt_tracker_sub_urls" />
          <SubscriptionRow kind="trackers" />
        </If>
        <ToggleSetting name="bt_announce_all_tiers" title={t("setBtAnnounceAllTiers")} />
        <ToggleSetting name="bt_announce_all_trackers" title={t("setBtAnnounceAllTrackers")} />
      </Section>
      <Section title={t("setSecFindPeers")}>
        <ToggleSetting name="bt_enable_dht" title={t("setBtEnableDht")} description={t("setBtEnableDhtDesc")} />
        <ToggleSetting name="bt_enable_lsd" title={t("setBtEnableLsd")} />
        <ToggleSetting name="bt_enable_webseed" title={t("setBtEnableWebseed")} />
      </Section>
    </HostSettingsPage>
  );
}

export function BtI2pPage(): JSX.Element {
  const host = usePageHost();
  return (
    <HostSettingsPage title={t("setSubBtI2p")}>
      <Section>
        <ToggleSetting name="bt_i2p_enabled" title={t("setBtI2pEnabled")} description={t("setBtI2pEnabledDesc")} />
        <If when={host.settings.flag("bt_i2p_enabled")}>
          <TextSetting name="bt_i2p_sam_host" title={t("setBtI2pSamHost")} kind="code" />
          <NumberSetting name="bt_i2p_sam_port" title={t("setBtI2pSamPort")} />
          <ToggleSetting name="bt_i2p_mixed" title={t("setBtI2pMixed")} description={t("setBtI2pMixedDesc")} />
        </If>
      </Section>
    </HostSettingsPage>
  );
}
