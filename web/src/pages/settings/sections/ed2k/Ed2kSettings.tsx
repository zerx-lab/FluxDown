// eD2K（crates/settings/src/sections/ed2k.rs）：主页面为查找文件（服务器入口、Kad 网络与节点入口）与连接（端口、UPnP、HighID 检测）；
// 服务器（列表 + server.met 订阅）、Kad 节点（nodes.dat 订阅 + 引导）各为一个子页。

import { useT } from '../../../../i18n'
import {
  DaemonNumberRow,
  DaemonSwitchRow,
  SettingsKids,
  SettingsPage,
  SettingsSection,
  SubpageRow,
  subpageTitle,
  useDaemonBool,
  useDaemonValue,
} from '../../kit'
import { ListEditorRow, SubscriptionStatusRow, listEntries } from '../subscription'
import { IdCheckRow, KadBootstrapRow } from './Ed2kProbes'

function MainSections() {
  const t = useT()
  const kadEnabled = useDaemonBool('ed2k_enable_kad')
  const subscribed = useDaemonBool('ed2k_server_sub_enabled')
  const custom = useDaemonValue('ed2k_server_list')
  const cached = useDaemonValue('ed2k_server_sub_cache')
  const nodeUrls = useDaemonValue('ed2k_nodes_dat_url')
  // 手填与订阅缓存去重后的服务器数，订阅开启时注明。
  const servers = new Set([...listEntries('comma', custom), ...(subscribed ? listEntries('comma', cached) : [])]).size
  const serverCount = t('setValueServers', { n: servers })
  const nodeSources = listEntries('lines', nodeUrls).filter((line) => !line.startsWith('#')).length
  return (
    <>
      <SettingsSection title={t('setSecFindFiles')}>
        <SubpageRow tab="servers" name="Ed2kServers" value={subscribed ? `${serverCount} · ${t('setValueSubscribed')}` : serverCount} />
        <SettingsKids open={kadEnabled} row={<DaemonSwitchRow configKey="ed2k_enable_kad" name="Ed2kEnableKad" />}>
          <SubpageRow tab="nodes" name="Ed2kNodes" value={t('setValueSubscriptions', { n: nodeSources })} />
        </SettingsKids>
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
      <SettingsKids open={subEnabled} row={<DaemonSwitchRow configKey="ed2k_server_sub_enabled" name="Ed2kServerSub" />}>
        <ListEditorRow configKey="ed2k_server_sub_urls" titleKey="setEd2kServerSubUrls" descKey="setEd2kServerSubUrlsDesc" placeholderKey="ed2kServerSubPlaceholder" format="lines" />
        <SubscriptionStatusRow kind="ed2kServers" />
      </SettingsKids>
    </SettingsSection>
  )
}

function NodesSection() {
  const t = useT()
  const kadEnabled = useDaemonBool('ed2k_enable_kad')
  return (
    <SettingsSection>
      <ListEditorRow
        configKey="ed2k_nodes_dat_url"
        titleKey="setEd2kNodesSubUrls"
        descKey="setEd2kNodesSubUrlsDesc"
        placeholderKey="ed2kNodesSubPlaceholder"
        format="lines"
        disabled={!kadEnabled}
        // 停用时在说明位置写原因。
        description={kadEnabled ? undefined : t('setNeedsOn', { name: t('setEd2kEnableKad') })}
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
      subpages={[
        { id: 'servers', label: subpageTitle(t, 'Ed2kServers'), content: <ServersSection /> },
        { id: 'nodes', label: subpageTitle(t, 'Ed2kNodes'), content: <NodesSection /> },
      ]}
    >
      <MainSections />
    </SettingsPage>
  )
}
