// eD2K（crates/settings/src/sections/ed2k.rs）：主页面为查找文件（Kad 网络）与连接（端口、UPnP、HighID 检测）；
// 服务器（列表 + server.met 订阅）、Kad 节点（nodes.dat 订阅 + 引导）各为一个子页。

import { useT } from '../../../../i18n'
import { DaemonNumberRow, DaemonSwitchRow, SettingsPage, SettingsSection, useDaemonBool } from '../../kit'
import { ListEditorRow, SubscriptionStatusRow } from '../subscription'
import { IdCheckRow, KadBootstrapRow } from './Ed2kProbes'

function MainSections() {
  const t = useT()
  return (
    <>
      <SettingsSection title={t('setSecFindFiles')}>
        <DaemonSwitchRow configKey="ed2k_enable_kad" name="Ed2kEnableKad" />
      </SettingsSection>
      <SettingsSection title={t('setSecConnection')}>
        <DaemonNumberRow configKey="ed2k_listen_port" name="Ed2kListenPort" />
        <DaemonSwitchRow configKey="ed2k_enable_upnp" name="Ed2kEnableUpnp" />
        <IdCheckRow />
      </SettingsSection>
    </>
  )
}

function ServersSection() {
  const subEnabled = useDaemonBool('ed2k_server_sub_enabled')
  return (
    <SettingsSection>
      <ListEditorRow configKey="ed2k_server_list" titleKey="setEd2kServerList" descKey="setEd2kServerListDesc" placeholderKey="ed2kServerPlaceholder" format="comma" />
      <DaemonSwitchRow configKey="ed2k_server_sub_enabled" name="Ed2kServerSub" />
      {subEnabled ? (
        <ListEditorRow configKey="ed2k_server_sub_urls" titleKey="setEd2kServerSubUrls" descKey="setEd2kServerSubUrlsDesc" placeholderKey="ed2kServerSubPlaceholder" format="lines" />
      ) : null}
      {subEnabled ? <SubscriptionStatusRow kind="ed2kServers" /> : null}
    </SettingsSection>
  )
}

function NodesSection() {
  const t = useT()
  const kadEnabled = useDaemonBool('ed2k_enable_kad')
  return (
    <SettingsSection {...(kadEnabled ? {} : { subtitle: t('setNeedsOn', { name: t('setEd2kEnableKad') }) })}>
      <ListEditorRow
        configKey="ed2k_nodes_dat_url"
        titleKey="setEd2kNodesSubUrls"
        descKey="setEd2kNodesSubUrlsDesc"
        placeholderKey="ed2kNodesSubPlaceholder"
        format="lines"
        disabled={!kadEnabled}
      />
      <SubscriptionStatusRow kind="ed2kNodes" />
      <KadBootstrapRow disabled={!kadEnabled} />
    </SettingsSection>
  )
}

export function Ed2kSettings() {
  const t = useT()
  return (
    <SettingsPage
      title={t('setPageEd2k')}
      tabs={[
        { id: 'main', label: t('setPageEd2k'), content: <MainSections /> },
        { id: 'servers', label: t('setSubEd2kServers'), content: <ServersSection /> },
        { id: 'nodes', label: t('setSubEd2kNodes'), content: <NodesSection /> },
      ]}
    />
  )
}
