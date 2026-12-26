// eD2K：怎样找到文件与怎样连接在主页面，服务器与 Kad 节点各有子页。结构与电脑端相同。
import type { JSX } from "nsh";
import { t } from "../../../i18n";
import { usePageHost } from "../../../shell";
import { Section } from "../../../ui";
import { SubpageRow } from "../../settings/PageRow";
import { HostSettingsPage, NumberSetting, ToggleSetting } from "../../settings/services/rows";
import { IdCheck, KadBootstrap } from "./Ed2kProbes";
import { ListSetting } from "./lists";
import { SubscriptionRow } from "./subscription";

export function Ed2kPage(): JSX.Element {
  const host = usePageHost();
  return (
    <HostSettingsPage title={t("setPageEd2k")}>
      <Section title={t("setSecFindFiles")}>
        <SubpageRow page="ed2kServers" />
        <ToggleSetting name="ed2k_enable_kad" title={t("setEd2kEnableKad")} description={t("setEd2kEnableKadDesc")} />
        <If when={host.settings.flag("ed2k_enable_kad")}>
          <SubpageRow page="ed2kNodes" />
        </If>
      </Section>
      <Section title={t("setSecConnection")}>
        <NumberSetting
          name="ed2k_listen_port"
          title={t("setEd2kListenPort")}
          description={t("setEd2kListenPortDesc")}
          zero={t("diagnosticsLogLevelAuto")}
        />
        <ToggleSetting name="ed2k_enable_upnp" title={t("setEd2kEnableUpnp")} description={t("setEd2kEnableUpnpDesc")} />
      </Section>
      <IdCheck />
    </HostSettingsPage>
  );
}

export function Ed2kServersPage(): JSX.Element {
  const host = usePageHost();
  return (
    <HostSettingsPage title={t("setSubEd2kServers")}>
      <Section>
        <ListSetting name="ed2k_server_list" />
        <ToggleSetting name="ed2k_server_sub_enabled" title={t("setEd2kServerSub")} description={t("setEd2kServerSubDesc")} />
        <If when={host.settings.flag("ed2k_server_sub_enabled")}>
          <ListSetting name="ed2k_server_sub_urls" />
          <SubscriptionRow kind="servers" />
        </If>
      </Section>
    </HostSettingsPage>
  );
}

export function Ed2kNodesPage(): JSX.Element {
  return (
    <HostSettingsPage title={t("setSubEd2kNodes")}>
      <Section>
        <ListSetting name="ed2k_nodes_dat_url" />
        <SubscriptionRow kind="nodes" />
      </Section>
      <KadBootstrap />
    </HostSettingsPage>
  );
}
