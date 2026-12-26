// 速度与连接（crates/settings/src/sections/speed.rs）：限速、连接；加速、aria2 选项各为一个子页。
// 游戏模式（按本机负载自动限速）的设置 Web 尚未提供。

import { useT } from '../../../../i18n'
import { daemonSyncKey } from '../../../../lib/settingsCatalog'
import { ThreadsRiskCallout } from '../../../../lib/ThreadsRiskCallout'
import { Switch } from '../../../../ui'
import {
  DaemonNumberRow,
  DaemonSwitchRow,
  SettingsPage,
  SettingsRow,
  SettingsSection,
  settingText,
  setDaemonBool,
  useDaemonBool,
  useDaemonNumber,
} from '../../kit'
import { Aria2OptionsEditor } from './Aria2OptionsEditor'
import { AutoCountRow } from './AutoCountRow'
import { RateLimitRow } from './RateLimitField'

function MainSections() {
  const t = useT()
  const autoSegments = useDaemonNumber('default_segments') === 0
  return (
    <>
      <SettingsSection title={t('setSecLimits')} subtitle={t('setBtMaxConnectionsDesc')}>
        <RateLimitRow configKey="speed_limit_bytes" name="SpeedLimit" />
        <RateLimitRow configKey="upload_limit_bytes" name="UploadLimit" />
      </SettingsSection>
      <SettingsSection title={t('setSecConnection')}>
        <AutoCountRow
          configKey="default_segments"
          customDefault={16}
          name="DefaultThreads"
          footer={(segments) => <ThreadsRiskCallout segments={segments} contentClassName="pb-3" />}
        />
        {autoSegments ? <DaemonNumberRow configKey="auto_max_connections" name="AutoMaxConnections" /> : null}
      </SettingsSection>
    </>
  )
}

function MultiNicRow() {
  const t = useT()
  const text = settingText(t, 'MultiNicEnabled')
  const checked = useDaemonBool('multi_nic_enabled')
  return (
    <SettingsRow {...text} help={`${t('multiNicHelpTitle')}\n${t('multiNicHelp')}`} compact syncKey={daemonSyncKey('multi_nic_enabled')}>
      <Switch checked={checked} onCheckedChange={(next) => setDaemonBool('multi_nic_enabled', next)} aria-label={text.title} />
    </SettingsRow>
  )
}

function BoostSection() {
  const cdnMulti = useDaemonBool('cdn_multi_enabled')
  return (
    <SettingsSection>
      <DaemonSwitchRow configKey="cdn_crowd_enabled" name="CdnCrowdEnabled" />
      <DaemonSwitchRow configKey="cdn_multi_enabled" name="CdnMultiEnabled" />
      {cdnMulti ? <AutoCountRow configKey="cdn_max_nodes" customDefault={2} name="CdnMaxNodes" /> : null}
      <MultiNicRow />
    </SettingsSection>
  )
}

export function SpeedSettings() {
  const t = useT()
  return (
    <SettingsPage
      title={t('setPageSpeed')}
      tabs={[
        { id: 'main', label: t('setPageSpeed'), content: <MainSections /> },
        { id: 'boost', label: t('setSubBoost'), content: <BoostSection /> },
        {
          id: 'aria2',
          label: t('setSubAria2'),
          content: (
            <SettingsSection subtitle={t('setSubAria2Note')}>
              <Aria2OptionsEditor />
            </SettingsSection>
          ),
        },
      ]}
    />
  )
}
