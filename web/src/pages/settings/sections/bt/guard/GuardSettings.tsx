// 防吸血（crates/settings/src/sections/bt_guard.rs）：`GuardEntrySection` 是 BT 主页面的三个入口；
// `GuardSettingsTab` 是「检测与限制」子页（总开关与统计、检测规则、客户端规则、限制方式、检测范围）；
// `GuardSourcesSections` 是「封禁名单」子页下的名单来源与证据上报。

import { useState } from 'react'
import { byteUnit } from '../../../../../lib/fileSizeUnits'
import { useFileSizeUnits } from '../../../../../lib/useFileSizeUnits'
import { useT } from '../../../../../i18n'
import { cn } from '../../../../../lib/cn'
import { cloudStatusKind, reportGate, reportSwitchDisabled } from '../../../../../lib/btGuard'
import type { CloudStatusKind } from '../../../../../lib/btGuard'
import type { BtGuardCloudStatusDto, BtGuardFilterSourceDto } from '../../../../../lib/rpc'
import { rpc } from '../../../../../lib/rpc'
import { toastRpcError } from '../../../../../lib/rpcToast'
import { daemonSyncKey } from '../../../../../lib/settingsCatalog'
import { formatBytes } from '../../../../downloads/model/task'
import { Button, ConfirmFooter, Dialog } from '../../../../../ui'
import { PathText } from '../../../../../ui/PathText'
import {
  DaemonEnumRow,
  DaemonNumberRow,
  DaemonSwitchRow,
  SettingsCustomRow,
  SettingsKids,
  SettingsSection,
  SettingsSwitchRow,
  SubpageRow,
  onOff,
  setDaemonBool,
  settingText,
  useDaemonBool,
  useDaemonValue,
} from '../../../kit'
import { ListEditorRow } from '../../subscription'
import { formatUnix } from '../../subscription/listFormat'
import { useGuardState, useLoggedIn } from './useGuard'
import type { GuardStateResult } from './useGuard'
import { ClientRulesSection } from './ClientRulesSection'

/** BT 主页面「防吸血」分组：三个子页入口，摘要取自总览。 */
export function GuardEntrySection({ disabled }: { disabled: boolean }) {
  const t = useT()
  const guardOn = useDaemonBool('bt_guard_enabled')
  const { data } = useGuardState(false)
  const counts = data?.counts
  return (
    <SettingsSection title={t('setSecGuard')} disabled={disabled}>
      <SubpageRow tab="guard" name="BtGuard" value={onOff(t, guardOn)} />
      <SubpageRow tab="bans" name="BtBans" value={counts ? t('setValueItems', { n: counts.manual + counts.auto + counts.cloud + counts.file }) : undefined} />
      <SubpageRow tab="events" name="BtEvents" value={data ? t('setValueTodayItems', { n: data.stats.todayObserved + data.stats.todayEnforced }) : undefined} />
    </SettingsSection>
  )
}

function StatCell({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex min-w-0 flex-col gap-0.5">
      <span className="tabular truncate text-sm font-medium text-foreground">{value}</span>
      <span className="truncate text-xs text-muted-foreground">{label}</span>
    </div>
  )
}

/** 运行状态（含各层条目数与重载）和今日四项统计。 */
function StatsRow({ guard }: { guard: GuardStateResult }) {
  const t = useT()
  const units = useFileSizeUnits()
  const { data, error, reload } = guard
  const enabled = useDaemonBool('bt_guard_enabled')
  const failed = data === null && error !== null

  let headline: string
  let dot = 'bg-text-tertiary'
  if (!enabled) {
    headline = t('btGuardStatusDisabled')
  } else if (data) {
    headline = data.sessionActive ? t('btGuardSessionOn') : t('btGuardSessionOff')
    dot = data.sessionActive ? 'bg-success' : 'bg-warning'
  } else {
    headline = t(failed ? 'btGuardLoadFailed' : 'btGuardLoading')
  }

  return (
    <SettingsCustomRow className="flex flex-col gap-3">
      <div className="flex items-center justify-between gap-3">
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="flex min-w-0 items-center gap-1.5 text-sm text-foreground">
            <span aria-hidden className={cn('size-2 shrink-0 rounded-full transition-colors', dot)} />
            <span className="min-w-0">{headline}</span>
          </span>
          {data !== null ? <span className="text-xs text-muted-foreground">{t('btGuardCountsSummary', { ...data.counts })}</span> : null}
          {failed ? (
            <span role="alert" className="break-words text-xs text-destructive">
              {error}
            </span>
          ) : null}
        </div>
        <Button
          variant="outline"
          loading={data === null && !failed}
          onClick={() => {
            if (data !== null) rpc.daemon.bt.guard.cloudRefresh().catch(toastRpcError)
            reload()
          }}
        >
          {t('btGuardReload')}
        </Button>
      </div>
      <div className="grid grid-cols-2 gap-3 desktop:grid-cols-4">
        <StatCell label={t('setStatObserved')} value={String(data?.stats.todayObserved ?? 0)} />
        <StatCell label={t('setStatEnforced')} value={String(data?.stats.todayEnforced ?? 0)} />
        <StatCell label={t('btGuardStatBlocked')} value={String(data?.stats.todayBlockedConnections ?? 0)} />
        <StatCell label={t('setStatRefused')} value={formatBytes(data?.stats.todayRefusedBytes ?? 0, units)} />
      </div>
    </SettingsCustomRow>
  )
}

function useRuleLabels() {
  const t = useT()
  return { off: t('btGuardModeOff'), observe: t('setOptRuleObserve'), enforce: t('setOptRuleEnforce') }
}

/** 阈值是对应规则的从属行：规则不为「关闭」时展开。 */
function RulesSection({ disabled }: { disabled: boolean }) {
  const t = useT()
  const units = useFileSizeUnits()
  const labels = useRuleLabels()
  const excessive = useDaemonValue('bt_guard_rule_excessive').trim() !== 'off'
  const rewind = useDaemonValue('bt_guard_rule_rewind').trim() !== 'off'
  return (
    <SettingsSection title={t('setSecGuardRules')} disabled={disabled}>
      <DaemonEnumRow configKey="bt_guard_rule_fingerprint" name="BtGuardRuleFingerprint" labels={labels} />
      <SettingsKids open={excessive} row={<DaemonEnumRow configKey="bt_guard_rule_excessive" name="BtGuardRuleExcessive" labels={labels} />}>
        <DaemonNumberRow configKey="bt_guard_excess_ratio_pct" name="BtGuardExcessRatio" unit={t('btGuardUnitPercent')} />
        <DaemonNumberRow configKey="bt_guard_min_torrent_mib" name="BtGuardMinTorrent" unit={byteUnit(2, units)} />
      </SettingsKids>
      <DaemonEnumRow configKey="bt_guard_rule_rerequest" name="BtGuardRuleRerequest" labels={labels} />
      <SettingsKids open={rewind} row={<DaemonEnumRow configKey="bt_guard_rule_rewind" name="BtGuardRuleRewind" labels={labels} />}>
        <DaemonNumberRow configKey="bt_guard_rewind_tolerance_pct" name="BtGuardRewindTolerance" unit={t('btGuardUnitPercent')} />
      </SettingsKids>
      <DaemonEnumRow configKey="bt_guard_rule_lag" name="BtGuardRuleLag" labels={labels} />
    </SettingsSection>
  )
}

function ActionsSection({ disabled }: { disabled: boolean }) {
  const units = useFileSizeUnits()
  const t = useT()
  return (
    <SettingsSection title={t('setSecGuardActions')} disabled={disabled}>
      <DaemonNumberRow configKey="bt_guard_throttle_kib" name="BtGuardThrottleKib" unit={`${byteUnit(1, units)}/s`} />
      <DaemonNumberRow configKey="bt_guard_ban_base_hours" name="BtGuardBanBaseHours" unit={t('timeUnitHours')} />
      <DaemonNumberRow configKey="bt_guard_ban_max_days" name="BtGuardBanMaxDays" unit={t('timeUnitDays')} />
      <DaemonEnumRow
        configKey="bt_guard_downloading_max_action"
        name="BtGuardDownloadingMaxAction"
        labels={{
          observe: t('setOptRuleObserve'),
          throttle: t('btGuardDownloadingActionThrottle'),
          choke: t('btGuardActionChoke'),
          ban: t('btGuardDownloadingActionBan'),
        }}
      />
    </SettingsSection>
  )
}

function ScopeSection({ disabled }: { disabled: boolean }) {
  const t = useT()
  return (
    <SettingsSection title={t('setSecGuardScope')} disabled={disabled}>
      <DaemonSwitchRow configKey="bt_guard_skip_private" name="BtGuardSkipPrivate" />
      <DaemonSwitchRow configKey="bt_guard_skip_lan" name="BtGuardSkipLan" />
      <DaemonNumberRow configKey="bt_guard_ipv6_prefix" name="BtGuardIpv6Prefix" />
    </SettingsSection>
  )
}

const CLOUD_STATUS_TEXT: Record<Exclude<CloudStatusKind, 'ok'>, string> = {
  disabled: 'btGuardCloudDisabled',
  none: 'btGuardCloudNone',
  stale: 'btGuardCloudStale',
  rejected: 'btGuardCloudRejected',
  error: 'btGuardCloudLastError',
}

function CloudStatus({ cloud, enabled }: { cloud: BtGuardCloudStatusDto; enabled: boolean }) {
  const t = useT()
  const kind = cloudStatusKind(cloud, enabled)
  const hasDoc = kind !== 'disabled' && cloud.sequence > 0
  const problem =
    kind === 'ok'
      ? null
      : t(CLOUD_STATUS_TEXT[kind], { reason: cloud.rejectedReason ?? '', error: cloud.lastError ?? '' })
  const quiet = kind === 'none' || kind === 'disabled'
  const attribution = cloud.attribution ?? []
  return (
    <div className="flex flex-col gap-0.5 text-xs text-muted-foreground">
      {hasDoc ? (
        <>
          <span>{t('btGuardCloudSequence', { n: cloud.sequence })}</span>
          <span>{t('btGuardCloudEntries', { entries: cloud.entries, rules: cloud.clientRules })}</span>
          {cloud.updatedAt > 0 ? <span>{t('btGuardCloudUpdatedAt', { time: formatUnix(cloud.updatedAt) })}</span> : null}
          {cloud.expiresAt > 0 ? <span>{t('btGuardCloudExpiresAt', { time: formatUnix(cloud.expiresAt) })}</span> : null}
        </>
      ) : null}
      {problem !== null ? (
        <span role={quiet ? undefined : 'alert'} title={problem} className={cn('line-clamp-4 break-words', !quiet && 'text-destructive')}>
          {problem}
        </span>
      ) : null}
      {attribution.length > 0 ? (
        <div className="flex flex-col gap-0.5 pt-1.5">
          <span className="font-medium">{t('btGuardCloudAttribution')}</span>
          {attribution.map((line) => (
            <span key={line} className="break-words">
              {line}
            </span>
          ))}
        </div>
      ) : null}
    </div>
  )
}

function FilterSourceLine({ source }: { source: BtGuardFilterSourceDto }) {
  const t = useT()
  const detail = source.ok
    ? `${t('btGuardFilterEntries', { n: source.entries })} · ${source.updatedAt > 0 ? t('btGuardFilterUpdatedAt', { time: formatUnix(source.updatedAt) }) : t('btGuardFilterNeverUpdated')}`
    : t('btGuardFilterFailed', { error: source.error ?? '' })
  return (
    <li className="flex min-w-0 flex-col gap-0.5">
      <PathText path={source.url} className="font-mono text-xs text-foreground" />
      <span title={detail} className={cn('line-clamp-3 break-words text-xs', source.ok ? 'text-muted-foreground' : 'text-destructive')}>
        {detail}
      </span>
    </li>
  )
}

/** 订阅地址下方的逐源状态与「立即更新」。 */
function FilterStatus({ guard, disabled }: { guard: GuardStateResult; disabled: boolean }) {
  const t = useT()
  const [busy, setBusy] = useState(false)
  const sources = guard.data?.filterSources ?? []
  const refresh = async () => {
    setBusy(true)
    try {
      const result = await rpc.daemon.bt.guard.filterSourcesRefresh()
      guard.patch((prev) => ({ ...prev, filterSources: result.sources }))
      guard.reload()
    } catch (error) {
      toastRpcError(error)
    } finally {
      setBusy(false)
    }
  }
  return (
    <div className="flex items-start justify-between gap-3 px-4 pb-3">
      {sources.length === 0 ? (
        <span className="min-w-0 flex-1 text-xs text-muted-foreground">{t('btGuardFilterEmpty')}</span>
      ) : (
        <ul className="flex min-w-0 flex-1 flex-col gap-1.5">
          {sources.map((source) => (
            <FilterSourceLine key={source.url} source={source} />
          ))}
        </ul>
      )}
      <Button variant="outline" loading={busy} disabled={busy || disabled} onClick={() => void refresh()} className="shrink-0">
        {busy ? t('btGuardFilterRefreshing') : t('btGuardFilterRefresh')}
      </Button>
    </div>
  )
}

function SourcesSection({ guard, disabled }: { guard: GuardStateResult; disabled: boolean }) {
  const t = useT()
  const labels = useRuleLabels()
  const cloudEnabled = useDaemonBool('bt_guard_cloud_enabled')
  const cloudText = settingText(t, 'BtGuardCloudEnabled')
  return (
    <SettingsSection title={t('setSecGuardSources')}>
      <SettingsKids
        open={cloudEnabled}
        row={
          <SettingsSwitchRow
            {...cloudText}
            // 总开关关闭时在说明位置写原因。
            description={disabled ? t('setNeedsOn', { name: t('setBtGuardEnabled') }) : cloudText.description}
            checked={cloudEnabled}
            onCheckedChange={(next) => setDaemonBool('bt_guard_cloud_enabled', next)}
            disabled={disabled}
            syncKey={daemonSyncKey('bt_guard_cloud_enabled')}
          />
        }
      >
        <DaemonEnumRow configKey="bt_guard_cloud_mode" name="BtGuardCloudMode" labels={labels} disabled={disabled} />
        <SettingsCustomRow>
          {guard.data ? <CloudStatus cloud={guard.data.cloud} enabled={cloudEnabled} /> : <span className="text-xs text-muted-foreground">{t('btGuardLoading')}</span>}
        </SettingsCustomRow>
      </SettingsKids>
      <div>
        <ListEditorRow
          configKey="bt_guard_filter_urls"
          titleKey="setBtGuardFilterUrls"
          descKey="setBtGuardFilterUrlsDesc"
          placeholderKey="btGuardFilterUrlsPlaceholder"
          format="lines"
          description={disabled ? t('setNeedsOn', { name: t('setBtGuardEnabled') }) : undefined}
          disabled={disabled}
        />
        <FilterStatus guard={guard} disabled={disabled} />
      </div>
    </SettingsSection>
  )
}

function ReportSection({ disabled }: { disabled: boolean }) {
  const t = useT()
  const loggedIn = useLoggedIn()
  const enabled = useDaemonBool('bt_guard_report_enabled')
  const [consent, setConsent] = useState(false)
  const needLogin = reportGate(loggedIn) === 'needLogin'
  // 「关闭」永远可用：总开关关闭 / 未登录只阻止新开启，已开启的上报仍可关掉。
  const switchDisabled = reportSwitchDisabled({ enabled, loggedIn, guardDisabled: disabled })
  const text = settingText(t, 'BtGuardReportEnabled')
  return (
    <SettingsSection>
      <SettingsSwitchRow
        {...text}
        checked={enabled}
        switchDisabled={switchDisabled}
        disabled={switchDisabled}
        onCheckedChange={(next) => {
          if (next) setConsent(true)
          else setDaemonBool('bt_guard_report_enabled', false)
        }}
        {...(needLogin ? { footer: <span role="status" className="block pb-2 text-xs text-warning">{t('btGuardReportLoginRequired')}</span> } : {})}
      />
      <Dialog
        open={consent}
        onOpenChange={setConsent}
        title={t('btGuardReportConsentTitle')}
        footer={
          <ConfirmFooter
            okLabel={t('btGuardReportConsentConfirm')}
            onCancel={() => setConsent(false)}
            onOk={() => {
              setDaemonBool('bt_guard_report_enabled', true)
              setConsent(false)
            }}
          />
        }
      >
        <div className="flex flex-col gap-3 text-sm text-foreground">
          <p className="whitespace-pre-line">{t('btGuardReportConsentBody')}</p>
          <div className="flex flex-col gap-1 rounded-md border border-hairline p-3">
            <span className="text-xs font-medium">{t('btGuardReportContentsTitle')}</span>
            <span className="whitespace-pre-line text-xs text-muted-foreground">{t('btGuardReportContents')}</span>
          </div>
        </div>
      </Dialog>
    </SettingsSection>
  )
}

export function GuardSettingsTab() {
  const guard = useGuardState()
  const off = !useDaemonBool('bt_guard_enabled')
  return (
    <>
      <SettingsSection>
        <DaemonSwitchRow configKey="bt_guard_enabled" name="BtGuardEnabled" />
        <StatsRow guard={guard} />
      </SettingsSection>
      <RulesSection disabled={off} />
      <ClientRulesSection data={guard.data} disabled={off} />
      <ActionsSection disabled={off} />
      <ScopeSection disabled={off} />
    </>
  )
}

export function GuardSourcesSections() {
  const guard = useGuardState()
  const off = !useDaemonBool('bt_guard_enabled')
  return (
    <>
      <SourcesSection guard={guard} disabled={off} />
      <ReportSection disabled={off} />
    </>
  )
}
