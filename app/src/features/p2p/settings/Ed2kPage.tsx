// eD2K 设置：端口与 Kad、连通检测、服务器、节点。
import type { JSX } from "nsh";
import { t } from "../../../i18n";
import { usePageHost } from "../../../shell";
import { Section } from "../../../ui";
import { ProtocolProxy } from "../../settings/host/texts";
import { HostSettingsPage, NumberSetting, ToggleSetting } from "../../settings/services/rows";
import { IdCheck, KadBootstrap } from "./Ed2kProbes";
import { ListSetting } from "./lists";
import { SubscriptionRow } from "./subscription";

export function Ed2kPage(): JSX.Element {
  const host = usePageHost();
  return (
    <HostSettingsPage title={t("settingsCatEd2k")}>
      <Section>
        <NumberSetting name="ed2k_listen_port" title={t("ed2kListenPort")} description={t("ed2kListenPortDesc")} zero={t("diagnosticsLogLevelAuto")} />
        <ToggleSetting name="ed2k_enable_upnp" title={t("ed2kEnableUpnp")} description={t("ed2kEnableUpnpDesc")} />
        <ProtocolProxy name="proxy_protocol_ed2k" title={t("appEd2kProxy")} description={t("proxyProtocolEd2kUrlHint")} />
      </Section>
      <IdCheck />
      <Section title={t("settingsTabServers")}>
        <ListSetting name="ed2k_server_list" />
        <ToggleSetting name="ed2k_server_sub_enabled" title={t("ed2kServerSub")} description={t("ed2kServerSubDesc")} />
        <If when={host.settings.flag("ed2k_server_sub_enabled")}>
          <ListSetting name="ed2k_server_sub_urls" />
          <SubscriptionRow kind="servers" />
        </If>
      </Section>
      <Section title={t("settingsTabKadNodes")}>
        <ToggleSetting name="ed2k_enable_kad" title={t("ed2kEnableKad")} description={t("ed2kEnableKadDesc")} />
        <If when={host.settings.flag("ed2k_enable_kad")}>
          <ListSetting name="ed2k_nodes_dat_url" />
          <SubscriptionRow kind="nodes" />
        </If>
      </Section>
      <If when={host.settings.flag("ed2k_enable_kad")}>
        <KadBootstrap />
      </If>
    </HostSettingsPage>
  );
}
