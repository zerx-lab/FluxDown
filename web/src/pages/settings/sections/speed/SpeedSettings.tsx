// 速度与连接（crates/settings/src/sections/speed.rs）：限速、连接；加速、aria2 选项各为一个子页。
// 游戏模式只在桌面宿主运行（agent `GameModeService` 在 server 模式不可用），Web 不显示。

import { useT } from '../../../../i18n'
import { daemonSyncKey } from '../../../../lib/settingsCatalog'
import { ThreadsRiskCallout } from '../../../../lib/ThreadsRiskCallout'
import {
  DaemonNumberRow,
  DaemonSwitchRow,
  SettingsKids,
  SettingsPage,
  SettingsSection,
  SettingsSwitchRow,
  SubpageRow,
  settingText,
  setDaemonBool,
  subpageTitle,
  useDaemonBool,
  useDaemonNumber,
} from '../../kit'
import { Aria2OptionsEditor } from './Aria2OptionsEditor'
import { AutoCountRow } from './AutoCountRow'
import { RateLimitRow } from './RateLimitField'

function MainSections() {
  const t = useT()
  const autoSegments = useDaemonNumber('default_segments') === 0
  const cdnCrowd = useDaemonBool('cdn_crowd_enabled')
  return (
    <>
      <SettingsSection title={t('setSecLimits')} subtitle={t('setBtMaxConnectionsDesc')}>
        <RateLimitRow configKey="speed_limit_bytes" name="SpeedLimit" />
        <RateLimitRow configKey="upload_limit_bytes" name="UploadLimit" />
      </SettingsSection>
      <SettingsSection title={t('setSecConnection')}>
        <SettingsKids
          open={autoSegments}
          row={
            <AutoCountRow
              configKey="default_segments"
              customDefault={16}
              name="DefaultThreads"
              footer={(segments) => <ThreadsRiskCallout segments={segments} contentClassName="pb-3" />}
            />
          }
        >
          <DaemonNumberRow configKey="auto_max_connections" name="AutoMaxConnections" />
        </SettingsKids>
      </SettingsSection>
      <SettingsSection>
        <SubpageRow tab="boost" name="Boost" value={t(cdnCrowd ? 'setSubBoostCdnOn' : 'setValueOff')} />
        <SubpageRow tab="aria2" name="Aria2" />
      </SettingsSection>
    </>
  )
}

function MultiNicRow() {
  const t = useT()
  const text = settingText(t, 'MultiNicEnabled')
  const checked = useDaemonBool('multi_nic_enabled')
  return (
    <SettingsSwitchRow
      {...text}
      explain={{ hint: t('multiNicHelpHint'), title: t('multiNicHelpTitle'), body: t('multiNicHelp') }}
      checked={checked}
      onCheckedChange={(next) => setDaemonBool('multi_nic_enabled', next)}
      syncKey={daemonSyncKey('multi_nic_enabled')}
    />
  )
}

function BoostSection() {
  const cdnMulti = useDaemonBool('cdn_multi_enabled')
  return (
    <SettingsSection>
      <DaemonSwitchRow configKey="cdn_crowd_enabled" name="CdnCrowdEnabled" />
      <SettingsKids open={cdnMulti} row={<DaemonSwitchRow configKey="cdn_multi_enabled" name="CdnMultiEnabled" />}>
        <AutoCountRow configKey="cdn_max_nodes" customDefault={2} name="CdnMaxNodes" />
      </SettingsKids>
      <MultiNicRow />
    </SettingsSection>
  )
}

export function SpeedSettings() {
  const t = useT()
  return (
    <SettingsPage
      title={t('setPageSpeed')}
      subpages={[
        { id: 'boost', label: subpageTitle(t, 'Boost'), content: <BoostSection /> },
        {
          id: 'aria2',
          label: subpageTitle(t, 'Aria2'),
          content: (
            <SettingsSection subtitle={t('setSubAria2Note')}>
              <Aria2OptionsEditor />
            </SettingsSection>
          ),
        },
      ]}
    >
      <MainSections />
    </SettingsPage>
  )
}
