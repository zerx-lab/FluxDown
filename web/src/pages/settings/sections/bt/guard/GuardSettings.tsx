// 防吸血（crates/settings/src/sections/bt_guard.rs）：`GuardSettingsTab` 是「检测与限制」子页（总开关与统计、
// 检测规则、客户端规则、限制方式、检测范围）；`GuardSourcesSections` 是「封禁名单」子页下的名单来源与证据上报。

import { useState } from 'react'
import { byteUnit } from '../../../../../lib/fileSizeUnits'
import { useFileSizeUnits } from '../../../../../lib/useFileSizeUnits'
import { useT } from '../../../../../i18n'
import { cloudStatusKind, reportGate, reportSwitchDisabled } from '../../../../../lib/btGuard'
import type { CloudStatusKind } from '../../../../../lib/btGuard'
import type { BtGuardCloudStatusDto, BtGuardFilterSourceDto } from '../../../../../lib/rpc'
import { rpc } from '../../../../../lib/rpc'
import { toastRpcError } from '../../../../../lib/rpcToast'
import { formatBytes } from '../../../../downloads/model/task'
import { Button, ConfirmFooter, Dialog, Switch } from '../../../../../ui'
import {
  DaemonEnumRow,
  DaemonNumberRow,
  DaemonSwitchRow,
  SettingsCustomRow,
  SettingsRow,
  SettingsSection,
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

function LoadFailed({ message, onReload }: { message: string; onReload: () => void }) {
  const t = useT()
  return (
    <SettingsCustomRow className="flex items-center justify-between gap-3">
      <span role="alert" className="min-w-0 flex-1 text-xs text-destructive">
        {t('btGuardLoadFailed')}: {message}
      </span>
      <Button variant="outline" onClick={onReload}>
        {t('btGuardReload')}
      </Button>
    </SettingsCustomRow>
  )
}

function StatCell({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex min-w-0 flex-col gap-0.5">
      <span className="tabular text-title font-semibold text-foreground">{value}</span>
      <span className="truncate text-xs text-muted-foreground">{label}</span>
    </div>
  )
}

/** 总开关、运行状态（含各层条目数与重载）和今日四项统计。 */
function GeneralSection({ guard }: { guard: GuardStateResult }) {
  const t = useT()
  const units = useFileSizeUnits()
  const { data, error, reload } = guard
  const enabled = useDaemonBool('bt_guard_enabled')
  const status = !enabled ? t('btGuardStatusDisabled') : data ? (data.sessionActive ? t('btGuardSessionOn') : t('btGuardSessionOff')) : t('btGuardLoading')
  return (
    <SettingsSection>
      <DaemonSwitchRow configKey="bt_guard_enabled" name="BtGuardEnabled" />
      <SettingsCustomRow className="flex items-center justify-between gap-3">
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="text-sm text-foreground">{status}</span>
          {data !== null ? <span className="text-xs text-muted-foreground">{t('btGuardCountsSummary', { ...data.counts })}</span> : null}
        </div>
        {data !== null ? (
          <Button
            variant="outline"
            onClick={() => {
              rpc.daemon.bt.guard.cloudRefresh().catch(toastRpcError)
              reload()
            }}
          >
            {t('btGuardReload')}
          </Button>
        ) : null}
      </SettingsCustomRow>
      {data !== null ? (
        <SettingsCustomRow>
          <div className="grid grid-cols-2 gap-4 desktop:grid-cols-4">
            <StatCell label={t('setStatObserved')} value={String(data.stats.todayObserved)} />
            <StatCell label={t('setStatEnforced')} value={String(data.stats.todayEnforced)} />
            <StatCell label={t('btGuardStatBlocked')} value={String(data.stats.todayBlockedConnections)} />
            <StatCell label={t('setStatRefused')} value={formatBytes(data.stats.todayRefusedBytes, units)} />
          </div>
        </SettingsCustomRow>
      ) : null}
      {error !== null && data === null ? <LoadFailed message={error} onReload={reload} /> : null}
    </SettingsSection>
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
    <SettingsSection title={t('setSecGuardRules')}>
      <DaemonEnumRow configKey="bt_guard_rule_fingerprint" name="BtGuardRuleFingerprint" labels={labels} disabled={disabled} />
      <DaemonEnumRow configKey="bt_guard_rule_excessive" name="BtGuardRuleExcessive" labels={labels} disabled={disabled} />
      {excessive ? <DaemonNumberRow configKey="bt_guard_excess_ratio_pct" name="BtGuardExcessRatio" unit={t('btGuardUnitPercent')} disabled={disabled} /> : null}
      {excessive ? <DaemonNumberRow configKey="bt_guard_min_torrent_mib" name="BtGuardMinTorrent" unit={byteUnit(2, units)} disabled={disabled} /> : null}
      <DaemonEnumRow configKey="bt_guard_rule_rerequest" name="BtGuardRuleRerequest" labels={labels} disabled={disabled} />
      <DaemonEnumRow configKey="bt_guard_rule_rewind" name="BtGuardRuleRewind" labels={labels} disabled={disabled} />
      {rewind ? <DaemonNumberRow configKey="bt_guard_rewind_tolerance_pct" name="BtGuardRewindTolerance" unit={t('btGuardUnitPercent')} disabled={disabled} /> : null}
      <DaemonEnumRow configKey="bt_guard_rule_lag" name="BtGuardRuleLag" labels={labels} disabled={disabled} />
    </SettingsSection>
  )
}

function ActionsSection({ disabled }: { disabled: boolean }) {
  const units = useFileSizeUnits()
  const t = useT()
  return (
    <SettingsSection title={t('setSecGuardActions')}>
      <DaemonNumberRow configKey="bt_guard_throttle_kib" name="BtGuardThrottleKib" unit={`${byteUnit(1, units)}/s`} disabled={disabled} />
      <DaemonNumberRow configKey="bt_guard_ban_base_hours" name="BtGuardBanBaseHours" unit={t('timeUnitHours')} disabled={disabled} />
      <DaemonNumberRow configKey="bt_guard_ban_max_days" name="BtGuardBanMaxDays" unit={t('timeUnitDays')} disabled={disabled} />
      <DaemonEnumRow
        configKey="bt_guard_downloading_max_action"
        name="BtGuardDownloadingMaxAction"
        labels={{
          observe: t('setOptRuleObserve'),
          throttle: t('btGuardDownloadingActionThrottle'),
          choke: t('btGuardActionChoke'),
          ban: t('btGuardDownloadingActionBan'),
        }}
        disabled={disabled}
      />
    </SettingsSection>
  )
}

function ScopeSection({ disabled }: { disabled: boolean }) {
  const t = useT()
  return (
    <SettingsSection title={t('setSecGuardScope')}>
      <DaemonSwitchRow configKey="bt_guard_skip_private" name="BtGuardSkipPrivate" disabled={disabled} />
      <DaemonSwitchRow configKey="bt_guard_skip_lan" name="BtGuardSkipLan" disabled={disabled} />
      <DaemonNumberRow configKey="bt_guard_ipv6_prefix" name="BtGuardIpv6Prefix" disabled={disabled} />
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

function CloudStatusCard({ cloud, enabled }: { cloud: BtGuardCloudStatusDto; enabled: boolean }) {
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
    <SettingsCustomRow className="flex flex-col gap-2">
      {hasDoc ? (
        <div className="flex flex-col gap-0.5 text-xs text-muted-foreground">
          <span className="text-sm text-foreground">{t('btGuardCloudSequence', { n: cloud.sequence })}</span>
          <span>{t('btGuardCloudEntries', { entries: cloud.entries, rules: cloud.clientRules })}</span>
          {cloud.updatedAt > 0 ? <span>{t('btGuardCloudUpdatedAt', { time: formatUnix(cloud.updatedAt) })}</span> : null}
          {cloud.expiresAt > 0 ? <span>{t('btGuardCloudExpiresAt', { time: formatUnix(cloud.expiresAt) })}</span> : null}
        </div>
      ) : null}
      {problem !== null ? (
        <span
          role={quiet ? undefined : 'alert'}
          title={problem}
          className={quiet ? 'line-clamp-4 break-words text-xs text-muted-foreground' : 'line-clamp-4 break-words text-xs text-destructive'}
        >
          {problem}
        </span>
      ) : null}
      {attribution.length > 0 ? (
        <div className="flex flex-col gap-0.5 border-t border-hairline pt-2 text-caption text-text-tertiary">
          <span>{t('btGuardCloudAttribution')}</span>
          {attribution.map((line) => (
            <span key={line} className="break-words">
              {line}
            </span>
          ))}
        </div>
      ) : null}
    </SettingsCustomRow>
  )
}

function FilterSourceLine({ source }: { source: BtGuardFilterSourceDto }) {
  const t = useT()
  const detail = source.ok
    ? `${t('btGuardFilterEntries', { n: source.entries })} · ${source.updatedAt > 0 ? t('btGuardFilterUpdatedAt', { time: formatUnix(source.updatedAt) }) : t('btGuardFilterNeverUpdated')}`
    : t('btGuardFilterFailed', { error: source.error ?? '' })
  return (
    <li className="flex min-w-0 flex-col gap-0.5 py-1.5">
      <span title={source.url} className="truncate font-mono text-xs text-foreground">
        {source.url}
      </span>
      <span title={detail} className={source.ok ? 'line-clamp-3 break-words text-xs text-muted-foreground' : 'line-clamp-3 break-words text-xs text-destructive'}>
        {detail}
      </span>
    </li>
  )
}

function FilterStatusRow({ guard, disabled }: { guard: GuardStateResult; disabled: boolean }) {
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
    <SettingsCustomRow className="flex flex-col gap-2">
      <div className="flex items-center justify-between gap-3">
        {sources.length === 0 ? <span className="text-xs text-muted-foreground">{t('btGuardFilterEmpty')}</span> : <span />}
        <Button variant="outline" loading={busy} disabled={busy || disabled} onClick={() => void refresh()} className="shrink-0">
          {busy ? t('btGuardFilterRefreshing') : t('btGuardFilterRefresh')}
        </Button>
      </div>
      {sources.length > 0 ? <ul className="flex flex-col divide-y divide-hairline">{sources.map((source) => <FilterSourceLine key={source.url} source={source} />)}</ul> : null}
    </SettingsCustomRow>
  )
}

function SourcesSection({ guard, disabled }: { guard: GuardStateResult; disabled: boolean }) {
  const t = useT()
  const labels = useRuleLabels()
  const cloudEnabled = useDaemonBool('bt_guard_cloud_enabled')
  return (
    <SettingsSection
      title={t('setSecGuardSources')}
      {...(disabled ? { subtitle: t('setNeedsOn', { name: t('setBtGuardEnabled') }) } : {})}
    >
      <DaemonSwitchRow configKey="bt_guard_cloud_enabled" name="BtGuardCloudEnabled" disabled={disabled} />
      {cloudEnabled ? <DaemonEnumRow configKey="bt_guard_cloud_mode" name="BtGuardCloudMode" labels={labels} disabled={disabled} /> : null}
      {cloudEnabled && guard.data ? <CloudStatusCard cloud={guard.data.cloud} enabled={cloudEnabled} /> : null}
      <ListEditorRow
        configKey="bt_guard_filter_urls"
        titleKey="setBtGuardFilterUrls"
        descKey="setBtGuardFilterUrlsDesc"
        placeholderKey="btGuardFilterUrlsPlaceholder"
        format="lines"
        disabled={disabled}
      />
      <FilterStatusRow guard={guard} disabled={disabled} />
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
      <SettingsRow
        {...text}
        compact
        disabled={switchDisabled}
        {...(needLogin ? { footer: <span role="status" className="block pb-2 text-xs text-warning">{t('btGuardReportLoginRequired')}</span> } : {})}
      >
        <Switch
          checked={enabled}
          disabled={switchDisabled}
          aria-label={text.title}
          onCheckedChange={(next) => {
            if (next) setConsent(true)
            else setDaemonBool('bt_guard_report_enabled', false)
          }}
        />
      </SettingsRow>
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
      <GeneralSection guard={guard} />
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
