// BitTorrent（crates/settings/src/sections/bt.rs）：主页面（总开关、下载、做种、连接与防吸血入口）与子页停止条件、
// 端口与传输、Tracker 与节点、I2P；防吸血的三个子页见 `guard/`。总开关关闭时其余分组停用但仍可见。

import { Plus } from 'lucide-react'
import { useState } from 'react'
import { useT } from '../../../../i18n'
import { daemonConfigField } from '../../../../lib/rpc'
import type { BtPortStatusDto } from '../../../../lib/rpc'
import { daemonSyncKey } from '../../../../lib/settingsCatalog'
import { Button, SegmentedTabs, Tooltip } from '../../../../ui'
import {
  DaemonEnumRow,
  DaemonNumberRow,
  DaemonSwitchRow,
  DaemonTextRow,
  DropdownField,
  NumberField,
  SettingsKids,
  SettingsPage,
  SettingsRow,
  SettingsSection,
  SettingsSwitchRow,
  SubpageRow,
  WIDTH_CONTROL,
  camel,
  onOff,
  setDaemon,
  setDaemonBool,
  setDaemonNumber,
  settingText,
  subpageTitle,
  useDaemonBool,
  useDaemonNumber,
  useDaemonValue,
} from '../../kit'
import { ListEditorRow, SubscriptionStatusRow, listEntries } from '../subscription'
import { GuardBansTab } from './guard/GuardBans'
import { GuardEventsTab } from './guard/GuardEvents'
import { GuardEntrySection, GuardSettingsTab, GuardSourcesSections } from './guard/GuardSettings'
import { mappingSummaryKey, portMappingSegments, portSegmentText } from './portStatus'
import type { PortSegment } from './portStatus'
import { usePortStatus } from './usePortStatus'

/** 停止条件摘要：只列出已启用（非 0）的条件，按组合方式连接。 */
function useStopSummary(): string {
  const t = useT()
  const ratio = useDaemonNumber('bt_seed_ratio_limit')
  const postRatio = useDaemonNumber('bt_seed_post_ratio_limit')
  const minutes = useDaemonNumber('bt_seed_time_limit_minutes')
  const unit = useDaemonValue('bt_seed_time_limit_unit')
  const inactive = useDaemonNumber('bt_seed_inactive_time_limit_minutes')
  const inactiveUnit = useDaemonValue('bt_seed_inactive_time_limit_unit')
  const operator = useDaemonValue('bt_seed_limit_operator')

  // 整数倍率保留一位小数（`2.0`）。
  const ratioText = (value: number) => (Number.isInteger(value) ? value.toFixed(1) : String(value))
  const duration = (value: number, of: string) => `${value} ${t(of === 'hours' ? 'timeUnitHours' : of === 'days' ? 'timeUnitDays' : 'timeUnitMinutes')}`

  const parts: string[] = []
  if (ratio > 0) parts.push(t('setStopRatio', { n: ratioText(ratio) }))
  if (postRatio > 0) parts.push(t('setStopPostRatio', { n: ratioText(postRatio) }))
  if (minutes > 0) parts.push(duration(minutes, unit))
  if (inactive > 0) parts.push(t('setStopInactive', { n: duration(inactive, inactiveUnit) }))
  return parts.length === 0 ? t('setStopNever') : parts.join(t(operator === 'and' ? 'setStopAnd' : 'setStopOr'))
}

/** 生效的 Tracker 数：手填列表与订阅缓存（订阅开启时）去重后的非注释行。 */
function useTrackerCount(): number {
  const custom = useDaemonValue('bt_custom_trackers')
  const subscribed = useDaemonBool('bt_tracker_sub_enabled')
  const cache = useDaemonValue('bt_tracker_sub_cache')
  const entries = [...listEntries('lines', custom), ...(subscribed ? listEntries('lines', cache) : [])]
  return new Set(entries.filter((entry) => !entry.startsWith('#'))).size
}

function MainSections() {
  const t = useT()
  const status = usePortStatus()
  const configuredPort = useDaemonNumber('bt_port_start')
  // 实际监听端口；会话未运行或尚无快照时取配置的起始端口。
  const port = status?.running && status.listenPort ? status.listenPort : configuredPort
  const btEnabled = useDaemonBool('bt_enabled')
  const seedEnabled = useDaemonBool('bt_seed_enabled')
  const upnp = useDaemonBool('bt_enable_upnp')
  const i2p = useDaemonBool('bt_i2p_enabled')
  const stopSummary = useStopSummary()
  const trackers = useTrackerCount()
  const mappingKey = status?.running && upnp ? mappingSummaryKey(status) : null
  const enableText = settingText(t, 'BtEnabled')
  return (
    <>
      <SettingsSection>
        {/* 说明位置显示实际监听端口。 */}
        <SettingsSwitchRow
          {...enableText}
          description={t('setBtListeningOn', { port })}
          checked={btEnabled}
          onCheckedChange={(next) => setDaemonBool('bt_enabled', next)}
          syncKey={daemonSyncKey('bt_enabled')}
        />
      </SettingsSection>
      <SettingsSection title={t('setSecBtDownload')} disabled={!btEnabled}>
        <DaemonEnumRow configKey="bt_piece_order" name="BtPieceOrder" labels={{ rarest: t('setOptPieceRarest'), sequential: t('setOptPieceSequential') }} />
        <DaemonSwitchRow configKey="bt_first_last_pieces_first" name="BtFirstLastPiecesFirstDefault" />
        <DaemonSwitchRow configKey="bt_selection_auto_default" name="BtSelectionAutoDefault" />
      </SettingsSection>
      <SettingsSection title={t('setSecSeeding')} disabled={!btEnabled}>
        <SettingsKids open={seedEnabled} row={<DaemonSwitchRow configKey="bt_seed_enabled" name="BtSeedEnabled" />}>
          <DaemonSwitchRow configKey="bt_auto_reseed" name="BtAutoReseed" />
          <DaemonNumberRow configKey="bt_seed_max_active" name="BtSeedMaxActive" />
          <SubpageRow tab="stop" name="BtStop" value={stopSummary} />
        </SettingsKids>
      </SettingsSection>
      <SettingsSection title={t('setSecConnection')} disabled={!btEnabled}>
        <SubpageRow tab="port" name="BtPort" value={mappingKey ? `${port} · ${t(mappingKey)}` : String(port)} />
        <SubpageRow tab="peers" name="BtPeers" value={t('setValueTrackers', { n: trackers })} />
        <SubpageRow tab="i2p" name="BtI2p" value={onOff(t, i2p)} />
      </SettingsSection>
      <GuardEntrySection disabled={!btEnabled} />
    </>
  )
}

/** 时长限制：数字 + 单位下拉并排（0 = 不限），两者合占分组控件宽度。 */
function DurationRow({ valueKey, unitKey, name }: { valueKey: string; unitKey: string; name: string }) {
  const t = useT()
  const text = settingText(t, name)
  const value = useDaemonNumber(valueKey)
  const unit = useDaemonValue(unitKey)
  const field = daemonConfigField(valueKey)
  const unitOptions = (daemonConfigField(unitKey)?.options ?? []).map((option) => ({ value: option, label: t(`timeUnit${camel(option)}`) }))
  return (
    <SettingsRow {...text} syncKey={daemonSyncKey(valueKey)}>
      <div className={`flex items-center gap-1 ${WIDTH_CONTROL}`}>
        <NumberField
          value={value}
          {...(field?.min !== undefined ? { min: field.min } : {})}
          {...(field?.max !== undefined ? { max: field.max } : {})}
          zeroLabel={t('setValueUnlimited')}
          aria-label={text.title}
          className="min-w-0 flex-1 mobile:w-auto desktop:w-auto"
          onCommit={(next) => setDaemonNumber(valueKey, next)}
        />
        <DropdownField value={unit} options={unitOptions} aria-label={text.title} className="shrink-0 mobile:w-28 desktop:w-[88px]" onValueChange={(next) => setDaemon(unitKey, next)} />
      </div>
    </SettingsRow>
  )
}

function OperatorRow() {
  const t = useT()
  const text = settingText(t, 'BtSeedConditionsOperator')
  const operator = useDaemonValue('bt_seed_limit_operator')
  return (
    <SettingsRow {...text} syncKey={daemonSyncKey('bt_seed_limit_operator')}>
      <SegmentedTabs
        aria-label={text.title}
        value={operator}
        items={[
          { value: 'or', label: t('setOptMatchAny') },
          { value: 'and', label: t('setOptMatchAll') },
        ]}
        onValueChange={(next) => setDaemon('bt_seed_limit_operator', next)}
      />
    </SettingsRow>
  )
}

function StopSections() {
  const t = useT()
  return (
    <>
      <SettingsSection>
        <OperatorRow />
        <DaemonNumberRow configKey="bt_seed_ratio_limit" name="BtSeedRatioLimit" step={0.1} unit={t('btSeedRatioUnit')} zeroLabel={t('setValueUnlimited')} />
        <DaemonNumberRow configKey="bt_seed_post_ratio_limit" name="BtSeedPostRatioLimit" step={0.1} unit={t('btSeedRatioUnit')} zeroLabel={t('setValueUnlimited')} />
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

function ListenerRow({ status }: { status: BtPortStatusDto | null }) {
  const t = useT()
  let listener: string
  if (!status) listener = t('btListenerUnavailable')
  else if (!status.running) listener = t('btListenerIdle')
  else if (!status.listenPort) listener = t('btListenerNoPort')
  else listener = t('btListenerActive', { port: status.listenPort })
  return (
    <SettingsRow title={t('setBtListenerStatus')} description={t('btReachabilityUnverified')}>
      <span className="block text-xs text-muted-foreground">{listener}</span>
    </SettingsRow>
  )
}

/** 映射状态行：外网地址作说明，各端口的映射结果靠右逐段列出。 */
function PortMappingRow({ segments }: { segments: PortSegment[] }) {
  const t = useT()
  const external = segments.find((segment) => segment.kind === 'externalIp')
  return (
    <SettingsRow title={t('setBtPortMappingStatus')} description={external ? portSegmentText(t, external).text : undefined}>
      <div className="flex min-w-0 flex-col gap-0.5 desktop:items-end">
        {segments
          .filter((segment) => segment.kind !== 'externalIp')
          .map((segment, index) => {
            const { text, full } = portSegmentText(t, segment)
            const label = <span className="block max-w-[320px] min-w-0 truncate text-xs text-muted-foreground">{text}</span>
            return full === null ? (
              <span key={index} className="max-w-full min-w-0">
                {label}
              </span>
            ) : (
              <Tooltip key={index} content={<span className="whitespace-pre-line break-words">{full}</span>}>
                <span className="max-w-full min-w-0" title={full}>
                  {label}
                </span>
              </Tooltip>
            )
          })}
      </div>
    </SettingsRow>
  )
}

function PortSections() {
  const t = useT()
  const status = usePortStatus()
  const upnp = useDaemonBool('bt_enable_upnp')
  const utp = useDaemonBool('bt_enable_utp')
  return (
    <>
      <SettingsSection title={t('setSecPort')} subtitle={t('setSecPortDesc')}>
        <DaemonNumberRow configKey="bt_port_start" name="BtListenPortStart" />
        <DaemonNumberRow configKey="bt_port_end" name="BtListenPortEnd" />
        <ListenerRow status={status} />
        <SettingsKids open={upnp} row={<DaemonSwitchRow configKey="bt_enable_upnp" name="BtEnableUpnp" />}>
          <PortMappingRow segments={status ? portMappingSegments(status) : []} />
        </SettingsKids>
      </SettingsSection>
      <SettingsSection title={t('setSecTransport')}>
        <DaemonEnumRow configKey="bt_mse_mode" name="BtMseMode" labels={{ disabled: t('setOptMseOff'), enabled: t('setOptMsePrefer'), forced: t('setOptMseRequire') }} />
        <SettingsKids open={utp} row={<DaemonSwitchRow configKey="bt_enable_utp" name="BtEnableUtp" />}>
          <DaemonEnumRow configKey="bt_utp_congestion" name="BtUtpCongestion" labelPrefix="btUtpCongestion" />
        </SettingsKids>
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
        <SettingsKids open={subEnabled} row={<DaemonSwitchRow configKey="bt_tracker_sub_enabled" name="BtTrackerSub" />}>
          <ListEditorRow configKey="bt_tracker_sub_urls" titleKey="setBtTrackerSubUrls" descKey="setBtTrackerSubUrlsDesc" placeholderKey="btTrackerSubPlaceholder" format="lines" />
          <SubscriptionStatusRow kind="btTrackers" />
        </SettingsKids>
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
      <SettingsKids open={i2p} row={<DaemonSwitchRow configKey="bt_i2p_enabled" name="BtI2pEnabled" />}>
        <DaemonTextRow configKey="bt_i2p_sam_host" name="BtI2pSamHost" />
        <DaemonNumberRow configKey="bt_i2p_sam_port" name="BtI2pSamPort" />
        <DaemonSwitchRow configKey="bt_i2p_mixed" name="BtI2pMixed" />
      </SettingsKids>
    </SettingsSection>
  )
}

export function BtSettings() {
  const t = useT()
  // 「添加条目」按钮在页标题右侧，对话框随封禁名单一起渲染（添加后刷新列表）。
  const [adding, setAdding] = useState(false)
  return (
    <SettingsPage
      title={t('setPageBt')}
      subpages={[
        { id: 'stop', label: subpageTitle(t, 'BtStop'), content: <StopSections /> },
        { id: 'port', label: subpageTitle(t, 'BtPort'), content: <PortSections /> },
        { id: 'peers', label: subpageTitle(t, 'BtPeers'), content: <PeersSections /> },
        { id: 'i2p', label: subpageTitle(t, 'BtI2p'), content: <I2pSection /> },
        { id: 'guard', label: subpageTitle(t, 'BtGuard'), content: <GuardSettingsTab /> },
        {
          id: 'bans',
          label: subpageTitle(t, 'BtBans'),
          wide: true,
          action: (
            <Button variant="primary" icon={Plus} onClick={() => setAdding(true)}>
              {t('btGuardAddEntry')}
            </Button>
          ),
          content: (
            <>
              <GuardBansTab adding={adding} onAddingChange={setAdding} />
              <GuardSourcesSections />
            </>
          ),
        },
        { id: 'events', label: subpageTitle(t, 'BtEvents'), wide: true, content: <GuardEventsTab /> },
      ]}
    >
      <MainSections />
    </SettingsPage>
  )
}
