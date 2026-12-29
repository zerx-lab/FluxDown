// 社区加速（GPUI `crates/account/src/pages/community.rs`）：本月贡献、加速资格与「帮助其他用户」开关。
// 加速由 FluxCloud 按账号权益决定，这里没有开关。打开页面、手动刷新与月初重新统计时读取，不轮询。

import { CloudUpload, RotateCw, Zap } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { CommunityLimitsParams, CommunityStateDto } from '../../../../lib/rpc/protocol'
import { useByteFormatter } from '../../../../lib/useFileSizeUnits'
import { Badge, Button, Icon, Select, Switch, confirmDialog, toast } from '../../../../ui'
import { formatBytes } from '../../../downloads/model/task'
import { SettingsCustomRow, SettingsSection } from '../../kit'
import { CommunityReportDialog } from './CommunityReportDialog'
import {
  COMMUNITY_PRIVACY_URL,
  DAILY_CHOICES,
  SPEED_CHOICES,
  accelerationLine,
  durationLine,
  limitChoices,
  resetWait,
  sharingStatus,
} from './community'
import type { CommunityLine } from './community'
import { accountErrorKey } from './errorText'

/** `setTimeout` 的上限（约 24.8 天）；到点后按最新的重置时刻再排一次。 */
const MAX_TIMEOUT_MS = 2 ** 31 - 1

function Stat({ value, label }: { value: string; label: string }) {
  return (
    <div className="flex min-w-0 flex-1 basis-24 flex-col gap-0.5">
      <div className="tabular truncate text-title font-semibold text-foreground">{value}</div>
      <div className="text-xs text-muted-foreground">{label}</div>
    </div>
  )
}

/** 调用方以账号 id 作 `key`，换账号即重建，不会显示前一个账号的数据。 */
export function CommunityCard({ disabled }: { disabled: boolean }) {
  const t = useT()
  const fmtBytes = useByteFormatter(formatBytes)
  const [state, setState] = useState<CommunityStateDto | null>(null)
  const [failed, setFailed] = useState(false)
  const [busy, setBusy] = useState(false)
  const [reporting, setReporting] = useState(false)
  // 每次请求有结果之后重新计时。
  const [settled, setSettled] = useState(0)
  const resetTries = useRef(0)
  // 只采用最后一次请求的结果。
  const latest = useRef(0)

  const run = useCallback(async (action: () => Promise<CommunityStateDto>, onError?: (error: unknown) => void) => {
    const ticket = ++latest.current
    setBusy(true)
    try {
      const next = await action()
      if (ticket !== latest.current) return
      setState(next)
      setFailed(false)
    } catch (error) {
      if (ticket !== latest.current) return
      setFailed(true)
      onError?.(error)
    }
    setBusy(false)
    setSettled((count) => count + 1)
  }, [])

  useEffect(() => {
    if (disabled) return
    void run(() => rpc.agent.community.get())
    return () => {
      latest.current += 1
    }
  }, [disabled, run])

  const resetsAt = state?.account?.month.resetsAt
  useEffect(() => {
    const at = resetsAt === undefined ? Number.NaN : Date.parse(resetsAt)
    const next = disabled || Number.isNaN(at) ? null : resetWait(at, Date.now(), resetTries.current)
    if (next === null) return
    const timer = setTimeout(
      () => {
        resetTries.current = next.tries
        // 重置时刻太远时分几次等，中途不请求。
        if (next.wait > MAX_TIMEOUT_MS) setSettled((count) => count + 1)
        else void run(() => rpc.agent.community.refresh())
      },
      Math.min(next.wait, MAX_TIMEOUT_MS),
    )
    return () => clearTimeout(timer)
  }, [disabled, resetsAt, settled, run])

  const lineText = (line: CommunityLine): string => {
    const time = durationLine(line.minutes ?? 0)
    return t(line.key, {
      time: t(time.key, time.params),
      date: line.at === undefined ? '' : new Date(line.at * 1000).toLocaleDateString(),
      n: line.count ?? 0,
    })
  }

  const toggle = async (enabled: boolean) => {
    if (enabled) {
      const agreed = await confirmDialog({
        title: t('communityConsentTitle'),
        description: t('communityConsentDesc'),
        okLabel: t('communityConsentOk'),
      })
      if (!agreed) return
    }
    await run(
      () => rpc.agent.community.setSharing({ enabled }),
      (error) => toast.key(accountErrorKey(error), 'error'),
    )
  }

  const limits = {
    uploadLimitBytes: state?.uploadLimitBytes ?? 0,
    dailyUploadBytes: state?.dailyUploadBytes ?? 0,
  }
  const setLimits = (params: CommunityLimitsParams) => {
    void run(
      () => rpc.agent.community.setLimits(params),
      (error) => toast.key(accountErrorKey(error), 'error'),
    )
  }

  const account = state?.account
  const status = state ? sharingStatus(state) : null
  const acceleration = account ? accelerationLine(account) : null
  const month = account?.month
  const ACCEL_KEYS = { on: 'communityAccelStatusOn', off: 'communityAccelStatusOff', unknown: 'communityAccelStatusUnknown' }

  return (
    <SettingsSection
      title={t('communityTitle')}
      subtitle={t('communityDesc')}
      action={
        <>
          {status ? <Badge tone={status.active ? 'success' : 'neutral'}>{t(status.key)}</Badge> : null}
          <Button
            variant="ghost"
            iconOnly
            disabled={disabled || busy}
            aria-label={t('communityRefresh')}
            title={t('communityRefresh')}
            onClick={() => void run(() => rpc.agent.community.refresh())}
          >
            <Icon icon={RotateCw} />
          </Button>
        </>
      }
    >
      <SettingsCustomRow className="flex flex-col gap-2 py-3">
        {month ? (
          <>
            <div className="flex flex-wrap gap-3">
              <Stat value={fmtBytes(month.uploadedBytes)} label={t('communityGiven')} />
              <Stat value={fmtBytes(month.downloadedBytes)} label={t('communityReceived')} />
              <Stat value={t('communityHelpedTimes', { n: month.timesHelped })} label={t('communityHelped')} />
            </div>
            <div className="text-xs text-muted-foreground">
              {t('communityResets', {
                date: new Date(month.resetsAt).toLocaleDateString(),
                size: fmtBytes(month.previousUploadedBytes),
              })}
            </div>
            {state?.stale || failed ? (
              <div className="text-xs text-warning">{t('communityStale', { time: new Date(account.updatedAtUnixMs).toLocaleString() })}</div>
            ) : null}
          </>
        ) : (
          <div className="text-xs text-muted-foreground">{t(failed ? 'communityLoadFailed' : 'communityLoading')}</div>
        )}
      </SettingsCustomRow>
      {acceleration ? (
        <SettingsCustomRow className="flex items-center gap-3 py-2">
          <Icon icon={Zap} className="text-muted-foreground" />
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <div className="text-sm font-medium text-foreground">{t('communityAccelTitle')}</div>
            <div className="text-xs text-muted-foreground">{lineText(acceleration.line)}</div>
            {account?.blocked?.message ? <div className="text-xs break-words text-warning">{account.blocked.message}</div> : null}
            <div className="text-xs text-muted-foreground">
              {t('communityPrivacy')}{' '}
              <a className="text-accent-text hover:underline" href={COMMUNITY_PRIVACY_URL} target="_blank" rel="noreferrer">
                {t('communityPrivacyLink')}
              </a>
            </div>
            <button type="button" className="self-start text-xs text-accent-text hover:underline disabled:opacity-50 coarse:min-h-touch" disabled={disabled} onClick={() => setReporting(true)}>
              {t('communityReportLink')}
            </button>
          </div>
          <Badge tone={acceleration.status === 'on' ? 'success' : 'neutral'} className="shrink-0">
            {t(ACCEL_KEYS[acceleration.status])}
          </Badge>
        </SettingsCustomRow>
      ) : null}
      {state ? (
        <SettingsCustomRow className="flex items-center gap-3 py-2">
          <Icon icon={CloudUpload} className="text-muted-foreground" />
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <div className="text-sm font-medium text-foreground">{t('communityShareTitle')}</div>
            <div className="text-xs text-muted-foreground">
              {t('communityShareDesc')}
            </div>
          </div>
          <Switch
            checked={state.sharing ?? false}
            // 账号受限时不能开启，但随时可以关闭。
            disabled={disabled || busy || (Boolean(account?.blocked) && !state.sharing)}
            onCheckedChange={(checked) => void toggle(checked)}
            aria-label={t('communityShareTitle')}
          />
        </SettingsCustomRow>
      ) : null}
      {state ? (
        <SettingsCustomRow className="flex flex-wrap gap-3 py-2">
          <label className="flex min-w-0 flex-1 basis-40 flex-col gap-1 text-xs text-muted-foreground">
            {t('communitySpeedLimit')}
            <Select
              value={String(limits.uploadLimitBytes)}
              onValueChange={(value) => setLimits({ uploadLimitBytes: Number(value) })}
              disabled={disabled || busy}
              aria-label={t('communitySpeedLimit')}
              options={limitChoices(SPEED_CHOICES, limits.uploadLimitBytes).map((bytes) => ({
                value: String(bytes),
                label: bytes === 0 ? t('communityUnlimited') : `${fmtBytes(bytes)}/s`,
              }))}
            />
          </label>
          <label className="flex min-w-0 flex-1 basis-40 flex-col gap-1 text-xs text-muted-foreground">
            {t('communityDailyLimit')}
            <Select
              value={String(limits.dailyUploadBytes)}
              onValueChange={(value) => setLimits({ dailyUploadBytes: Number(value) })}
              disabled={disabled || busy}
              aria-label={t('communityDailyLimit')}
              options={limitChoices(DAILY_CHOICES, limits.dailyUploadBytes).map((bytes) => ({
                value: String(bytes),
                label: bytes === 0 ? t('communityUnlimited') : fmtBytes(bytes),
              }))}
            />
          </label>
        </SettingsCustomRow>
      ) : null}
      {reporting ? <CommunityReportDialog onClose={() => setReporting(false)} /> : null}
    </SettingsSection>
  )
}
