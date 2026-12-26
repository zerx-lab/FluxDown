// BitTorrent（crates/settings/src/sections/bt.rs）：主页面为总开关、下载默认值与做种；停止条件、端口与传输、
// Tracker 与节点、I2P 与防吸血的三页各为一个子页。总开关关闭时只留主页面的开关。

import { useT } from '../../../../i18n'
import { daemonConfigField } from '../../../../lib/rpc'
import { daemonSyncKey } from '../../../../lib/settingsCatalog'
import { Switch, Tooltip } from '../../../../ui'
import {
  DaemonEnumRow,
  DaemonNumberRow,
  DaemonSwitchRow,
  DaemonTextRow,
  DropdownField,
  NumberField,
  SettingsPage,
  SettingsRow,
  SettingsSection,
  camel,
  setDaemon,
  setDaemonBool,
  setDaemonNumber,
  settingText,
  useDaemonBool,
  useDaemonNumber,
  useDaemonValue,
} from '../../kit'
import { ListEditorRow, SubscriptionStatusRow } from '../subscription'
import { GuardBansTab } from './guard/GuardBans'
import { GuardEventsTab } from './guard/GuardEvents'
import { GuardSettingsTab, GuardSourcesSections } from './guard/GuardSettings'
import { portMappingSegments, portSegmentText } from './portStatus'
import { usePortStatus } from './usePortStatus'

/** 总开关；说明位置显示实际监听端口（会话未运行时取配置的起始端口）。 */
function EnableRow() {
  const t = useT()
  const text = settingText(t, 'BtEnabled')
  const enabled = useDaemonBool('bt_enabled')
  const status = usePortStatus()
  const configured = useDaemonNumber('bt_port_start')
  const port = status?.running && status.listenPort ? status.listenPort : configured
  return (
    <SettingsRow title={text.title} description={t('setBtListeningOn', { port })} help={text.help} compact syncKey={daemonSyncKey('bt_enabled')}>
      <Switch checked={enabled} onCheckedChange={(next) => setDaemonBool('bt_enabled', next)} aria-label={text.title} />
    </SettingsRow>
  )
}

function MainSections({ btEnabled, seedEnabled }: { btEnabled: boolean; seedEnabled: boolean }) {
  const t = useT()
  return (
    <>
      <SettingsSection>
        <EnableRow />
      </SettingsSection>
      {btEnabled ? (
        <>
          <SettingsSection title={t('setSecBtDownload')}>
            <DaemonEnumRow
              configKey="bt_piece_order"
              name="BtPieceOrder"
              labels={{ rarest: t('setOptPieceRarest'), sequential: t('setOptPieceSequential') }}
            />
            <DaemonSwitchRow configKey="bt_first_last_pieces_first" name="BtFirstLastPiecesFirstDefault" />
            <DaemonSwitchRow configKey="bt_selection_auto_default" name="BtSelectionAutoDefault" />
          </SettingsSection>
          <SettingsSection title={t('setSecSeeding')}>
            <DaemonSwitchRow configKey="bt_seed_enabled" name="BtSeedEnabled" />
            {seedEnabled ? <DaemonSwitchRow configKey="bt_auto_reseed" name="BtAutoReseed" /> : null}
            {seedEnabled ? <DaemonNumberRow configKey="bt_seed_max_active" name="BtSeedMaxActive" /> : null}
          </SettingsSection>
        </>
      ) : null}
    </>
  )
}

/** 时长限制：数字 + 单位下拉同一行（GPUI `duration_control`）。 */
function DurationRow({ valueKey, unitKey, name }: { valueKey: string; unitKey: string; name: string }) {
  const t = useT()
  const text = settingText(t, name)
  const value = useDaemonNumber(valueKey)
  const unit = useDaemonValue(unitKey)
  const field = daemonConfigField(valueKey)
  const unitOptions = (daemonConfigField(unitKey)?.options ?? []).map((option) => ({ value: option, label: t(`timeUnit${camel(option)}`) }))
  return (
    <SettingsRow {...text} syncKey={daemonSyncKey(valueKey)}>
      <div className="flex items-center gap-2 mobile:w-full">
        <NumberField
          value={value}
          {...(field?.min !== undefined ? { min: field.min } : {})}
          {...(field?.max !== undefined ? { max: field.max } : {})}
          aria-label={text.title}
          onCommit={(next) => setDaemonNumber(valueKey, next)}
        />
        <DropdownField value={unit} options={unitOptions} aria-label={text.title} className="desktop:min-w-[88px] mobile:w-auto" onValueChange={(next) => setDaemon(unitKey, next)} />
      </div>
    </SettingsRow>
  )
}

function StopSections() {
  const t = useT()
  return (
    <>
      <SettingsSection subtitle={t('setBtMaxConnectionsDesc')}>
        <DaemonEnumRow
          configKey="bt_seed_limit_operator"
          name="BtSeedConditionsOperator"
          labels={{ or: t('setOptMatchAny'), and: t('setOptMatchAll') }}
        />
        <DaemonNumberRow configKey="bt_seed_ratio_limit" name="BtSeedRatioLimit" step={0.1} unit={t('btSeedRatioUnit')} />
        <DaemonNumberRow configKey="bt_seed_post_ratio_limit" name="BtSeedPostRatioLimit" step={0.1} unit={t('btSeedRatioUnit')} />
        <DurationRow valueKey="bt_seed_time_limit_minutes" unitKey="bt_seed_time_limit_unit" name="BtSeedTimeLimit" />
        <DurationRow valueKey="bt_seed_inactive_time_limit_minutes" unitKey="bt_seed_inactive_time_limit_unit" name="BtSeedInactiveTimeLimit" />
      </SettingsSection>
      <SettingsSection>
        <DaemonEnumRow
          configKey="bt_seed_then_action"
          name="BtSeedThenAction"
          labels={{ stop: t('setOptKeepTask'), delete: t('btSeedDeleteTask'), delete_files: t('btSeedDeleteTaskAndFiles') }}
        />
      </SettingsSection>
    </>
  )
}

/** 监听状态与端口映射共用一份状态轮询。 */
function PortStatusRows({ upnp }: { upnp: boolean }) {
  const t = useT()
  const status = usePortStatus()
  let listener: string
  if (!status) listener = t('btListenerUnavailable')
  else if (!status.running) listener = t('btListenerIdle')
  else if (!status.listenPort) listener = t('btListenerNoPort')
  else listener = t('btListenerActive', { port: status.listenPort })
  return (
    <>
      <SettingsRow title={t('setBtListenerStatus')} description={t('btReachabilityUnverified')} vertical>
        <span className="text-xs text-muted-foreground">{listener}</span>
      </SettingsRow>
      <DaemonSwitchRow configKey="bt_enable_upnp" name="BtEnableUpnp" />
      {upnp ? <PortMappingRow segments={status ? portMappingSegments(status) : []} /> : null}
    </>
  )
}

function PortMappingRow({ segments }: { segments: ReturnType<typeof portMappingSegments> }) {
  const t = useT()
  return (
    <SettingsRow title={t('setBtPortMappingStatus')} vertical>
      <div className="flex min-w-0 flex-wrap gap-x-3 gap-y-0.5">
        {segments.map((segment, index) => {
          const { text, full } = portSegmentText(t, segment)
          const label = <span className="block max-w-[320px] min-w-0 truncate text-xs text-muted-foreground">{text}</span>
          return full === null ? (
            <span key={index} className="min-w-0">{label}</span>
          ) : (
            <Tooltip key={index} content={<span className="whitespace-pre-line break-words">{full}</span>}>
              <span className="min-w-0" title={full}>{label}</span>
            </Tooltip>
          )
        })}
      </div>
    </SettingsRow>
  )
}

function PortSections() {
  const t = useT()
  const upnp = useDaemonBool('bt_enable_upnp')
  const utp = useDaemonBool('bt_enable_utp')
  return (
    <>
      <SettingsSection title={t('setSecPort')} subtitle={t('setSecPortDesc')}>
        <DaemonNumberRow configKey="bt_port_start" name="BtListenPortStart" />
        <DaemonNumberRow configKey="bt_port_end" name="BtListenPortEnd" />
        <PortStatusRows upnp={upnp} />
      </SettingsSection>
      <SettingsSection title={t('setSecTransport')}>
        <DaemonEnumRow
          configKey="bt_mse_mode"
          name="BtMseMode"
          labels={{ disabled: t('setOptMseOff'), enabled: t('setOptMsePrefer'), forced: t('setOptMseRequire') }}
        />
        <DaemonSwitchRow configKey="bt_enable_utp" name="BtEnableUtp" />
        {utp ? <DaemonEnumRow configKey="bt_utp_congestion" name="BtUtpCongestion" labelPrefix="btUtpCongestion" /> : null}
      </SettingsSection>
      <SettingsSection title={t('setSecConnections')}>
        <DaemonNumberRow configKey="bt_max_connections" name="BtMaxConnections" />
        <DaemonNumberRow configKey="bt_max_connections_per_torrent" name="BtMaxConnectionsPerTorrent" />
        <DaemonNumberRow configKey="bt_upload_slots" name="BtUploadSlots" />
      </SettingsSection>
    </>
  )
}

function PeersSections() {
  const t = useT()
  const subEnabled = useDaemonBool('bt_tracker_sub_enabled')
  return (
    <>
      <SettingsSection title={t('setSecTracker')}>
        <ListEditorRow configKey="bt_custom_trackers" titleKey="setBtTrackerList" descKey="setBtTrackerListDesc" placeholderKey="btTrackerPlaceholder" format="lines" />
        <DaemonSwitchRow configKey="bt_tracker_sub_enabled" name="BtTrackerSub" />
        {subEnabled ? (
          <ListEditorRow configKey="bt_tracker_sub_urls" titleKey="setBtTrackerSubUrls" descKey="setBtTrackerSubUrlsDesc" placeholderKey="btTrackerSubPlaceholder" format="lines" />
        ) : null}
        {subEnabled ? <SubscriptionStatusRow kind="btTrackers" /> : null}
        <DaemonSwitchRow configKey="bt_announce_all_tiers" name="BtAnnounceAllTiers" />
        <DaemonSwitchRow configKey="bt_announce_all_trackers" name="BtAnnounceAllTrackers" />
      </SettingsSection>
      <SettingsSection title={t('setSecFindPeers')}>
        <DaemonSwitchRow configKey="bt_enable_dht" name="BtEnableDht" />
        <DaemonSwitchRow configKey="bt_enable_lsd" name="BtEnableLsd" />
        <DaemonSwitchRow configKey="bt_enable_webseed" name="BtEnableWebseed" />
      </SettingsSection>
    </>
  )
}

function I2pSection() {
  const i2p = useDaemonBool('bt_i2p_enabled')
  return (
    <SettingsSection>
      <DaemonSwitchRow configKey="bt_i2p_enabled" name="BtI2pEnabled" />
      {i2p ? <DaemonTextRow configKey="bt_i2p_sam_host" name="BtI2pSamHost" /> : null}
      {i2p ? <DaemonNumberRow configKey="bt_i2p_sam_port" name="BtI2pSamPort" /> : null}
      {i2p ? <DaemonSwitchRow configKey="bt_i2p_mixed" name="BtI2pMixed" /> : null}
    </SettingsSection>
  )
}

export function BtSettings() {
  const t = useT()
  const btEnabled = useDaemonBool('bt_enabled')
  const seedEnabled = useDaemonBool('bt_seed_enabled')
  const tabs = [{ id: 'main', label: t('setPageBt'), content: <MainSections btEnabled={btEnabled} seedEnabled={seedEnabled} /> }]
  if (btEnabled) {
    if (seedEnabled) tabs.push({ id: 'stop', label: t('setSubBtStop'), content: <StopSections /> })
    tabs.push(
      { id: 'port', label: t('setSubBtPort'), content: <PortSections /> },
      { id: 'peers', label: t('setSubBtPeers'), content: <PeersSections /> },
      { id: 'i2p', label: t('setSubBtI2p'), content: <I2pSection /> },
      { id: 'guard', label: t('setSubBtGuard'), content: <GuardSettingsTab /> },
      {
        id: 'bans',
        label: t('setSubBtBans'),
        content: (
          <>
            <GuardBansTab />
            <GuardSourcesSections />
          </>
        ),
      },
      { id: 'events', label: t('setSubBtEvents'), content: <GuardEventsTab /> },
    )
  }
  return <SettingsPage title={t('setPageBt')} tabs={tabs} />
}
