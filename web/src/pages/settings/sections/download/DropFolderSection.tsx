import { useEffect, useRef, useState } from 'react'
import { ChevronDown, ChevronUp, Copy } from 'lucide-react'
import { useT, type TFunction } from '../../../../i18n'
import { copyText } from '../../../../lib/copy'
import { rpc, rpcStore, useRpcSelector, type DropFolderRejection, type DropFolderResult, type DropFolderStatus } from '../../../../lib/rpc'
import { BtFileRuleEditor } from './BtFileRuleEditor'
import { Button, ConfirmFooter, Dialog, Switch, toast } from '../../../../ui'
import { PathText } from '../../../../ui/PathText'
import { SettingsRow, SettingsSection, useDaemonBool } from '../../kit'
import {
  actionFeedback, btControls, dropFolderCommand, dropFolderConnection, dropFolderError, sourceLabel, splitResults, updateDropFolder,
  type DropFolderAction,
} from './dropFolder'

const api = rpc.daemon.dropFolder

function codeText(t: TFunction, code: string) {
  if (!code) return ''
  const key = `dropFolderCode_${code}`
  const text = t(key)
  return text === key ? t('dropFolderCode_failed') : text
}

export function DropFolderSection() {
  const t = useT()
  const connection = useRpcSelector(dropFolderConnection)
  // Keep only the ID of an unacknowledged retry across disconnects, never a replayable request.
  const [unconfirmed, setUnconfirmed] = useState('')
  const [deployed, setDeployed] = useState(false)
  if (connection === 'hidden' || (connection === 'offline' && !deployed)) return null
  if (connection === 'offline') {
    return <SettingsSection title={t('dropFolderTitle')}>
      <p role="status" className="px-4 py-3 text-sm wrap-anywhere">{unconfirmed
        ? t('dropFolderRetryFailed', { taskId: unconfirmed, reason: t('dropFolderOffline') })
        : t('dropFolderOffline')}</p>
    </SettingsSection>
  }
  return <ConnectedDropFolder unconfirmed={unconfirmed} setUnconfirmed={setUnconfirmed} setDeployed={setDeployed} />
}

async function execute(action: DropFolderAction, before: number | null, mounted: { current: boolean }) {
  switch (action.kind) {
    case 'refresh':
    case 'first':
    case 'next':
      return { status: await api.status(action.kind === 'next' ? { before: action.before } : {}), error: '' }
    case 'rules': {
      // A patch is not consent. Wait for the authoritative gates and the same page of receipts.
      let error = ''
      try {
        const snapshot = await rpc.daemon.config.patch(action.patch)
        rpcStore.update((state) => {
          if (!mounted.current || !state.snapshot || state.snapshot.daemon.config.revision > snapshot.revision) return state
          const daemon = { ...state.snapshot.daemon, config: snapshot }
          return { ...state, snapshot: { ...state.snapshot, daemon } }
        })
      } catch (failure) {
        error = dropFolderError(failure)
      }
      return { status: await api.status({ before }), error }
    }
    case 'rescan': return updateDropFolder(api.rescan, api.status)
    case 'retry':
    case 'master':
    case 'bt': {
      const command = dropFolderCommand(action)
      return updateDropFolder(() => command.kind === 'retry'
        ? api.retry(command.params) : api.configure(command.params), api.status)
    }
  }
}

interface Feedback {
  action: DropFolderAction
  error: string
}

function ConnectedDropFolder({ unconfirmed, setUnconfirmed, setDeployed }: {
  unconfirmed: string
  setUnconfirmed: (id: string) => void
  setDeployed: (value: boolean) => void
}) {
  const t = useT()
  const [status, setStatus] = useState<DropFolderStatus | null>(null)
  const [feedback, setFeedback] = useState<Feedback | null>(null)
  const [pending, setPending] = useState<DropFolderAction | null>({ kind: 'refresh' })
  const [before, setBefore] = useState<number | null>(null)
  const globalBt = useDaemonBool('bt_enabled')
  const mounted = useRef(false)

  useEffect(() => {
    let active = true
    mounted.current = true
    void api.status().then(
      (value) => {
        if (!active) return
        setDeployed(value.available)
        setStatus(value)
      },
      (error: unknown) => { if (active) setFeedback({ action: { kind: 'refresh' }, error: dropFolderError(error) }) },
    ).finally(() => { if (active) setPending(null) })
    return () => { active = false; mounted.current = false }
  }, [setDeployed])

  async function request(action: DropFolderAction) {
    if (pending) return
    setPending(action)
    setFeedback(null)
    setUnconfirmed(action.kind === 'retry' ? action.taskId : '')
    try {
      const response = await execute(action, before, mounted)
      if (!mounted.current) return
      setDeployed(response.status.available)
      setStatus(response.status)
      setFeedback({ action, error: response.error })
      if (action.kind !== 'rules') setBefore(action.kind === 'next' ? action.before : null)
      if (action.kind === 'retry' && !response.error) setUnconfirmed('')
    } catch (error) {
      if (!mounted.current) return
      setStatus(null)
      setFeedback({ action, error: dropFolderError(error) })
    } finally {
      if (mounted.current) setPending(null)
    }
  }

  if (status ? !status.available || status.issue === 'demo' : !feedback) return null
  const issue = status?.issue
  const message = feedback ? actionFeedback(t, feedback.action, feedback.error) : ''
  const props = { globalBt, pending, request }
  return (
    <SettingsSection title={t('dropFolderTitle')}>
      {issue && <div className="space-y-1 px-4 py-3 text-sm wrap-anywhere">
        <p role="alert">{codeText(t, issue)}</p>
      </div>}
      {status?.available && <DropFolderControls status={status} {...props} />}
      <div className="space-y-2 px-4 py-3 text-sm wrap-anywhere">
        <div className="flex flex-wrap gap-2">
          <Button loading={pending?.kind === 'refresh'} disabled={!!pending} onClick={() => request({ kind: 'refresh' })}>{t('dropFolderRefresh')}</Button>
          {status?.available && <Button loading={pending?.kind === 'rescan'} disabled={!!pending || !status.enabled || status.scanning}
            onClick={() => request({ kind: 'rescan' })}>{t('dropFolderRescan')}</Button>}
        </div>
        {status?.available && <p className="text-xs text-muted-foreground">{t('dropFolderRescanHint')}</p>}
        {message && <p role="status">{message}</p>}
        {unconfirmed && !pending && feedback?.action.kind !== 'retry' && <p role="status">{t('dropFolderRetryFailed', { taskId: unconfirmed, reason: t('dropFolderInterrupted') })}</p>}
      </div>
      {status?.available && <DropFolderResults status={status} {...props} paged={before !== null} />}
    </SettingsSection>
  )
}

function Guide() {
  const t = useT()
  return (
    <details className="text-sm wrap-anywhere">
      <summary className="cursor-pointer py-1 font-medium text-primary">{t('dropFolderPublish')}</summary>
      <div className="space-y-2 pt-1 text-muted-foreground">
        <p>{t('dropFolderPublishWrite')}</p><p>{t('dropFolderPublishRename')}</p><p>{t('dropFolderPublishReady')}</p><p>{t('dropFolderPublishKeep')}</p>
      </div>
    </details>
  )
}

function HostPath({ label, path }: { label: string; path: string }) {
  const t = useT()
  const [expanded, setExpanded] = useState(false)
  const action = t(expanded ? 'dropFolderHidePath' : 'dropFolderShowPath')
  return (
    <div className="flex min-w-0 items-center gap-2">
      <div className="min-w-0 flex-1">
        <div className="text-xs text-muted-foreground">{label}</div>
        {expanded ? <bdi className="select-text whitespace-pre-wrap wrap-anywhere">{path}</bdi> : <PathText path={path} />}
      </div>
      <Button iconOnly icon={expanded ? ChevronUp : ChevronDown} variant="ghost" aria-expanded={expanded}
        title={action} aria-label={`${label}: ${action}`} onClick={() => setExpanded(!expanded)} />
    </div>
  )
}

interface DropFolderProps {
  status: DropFolderStatus
  globalBt: boolean
  pending: DropFolderAction | null
  request: (action: DropFolderAction) => Promise<void>
}

function DropFolderControls({ status, globalBt, pending, request }: DropFolderProps) {
  const t = useT()
  const [confirming, setConfirming] = useState(false)
  const { input, output, enabled, btEnabled, rulesEnabled, generation } = status
  const { canToggle, canToggleMaster } = btControls(status, globalBt)
  const master = t('dropFolderEnabled')
  const bt = t('dropFolderBtEnabled')
  const paused = !globalBt ? (btEnabled ? 'dropFolderBtPausedGlobal' : 'dropFolderCode_bt_disabled')
    : !rulesEnabled ? (btEnabled ? 'dropFolderBtPausedRules' : 'dropFolderCode_rules_disabled') : ''
  return (
    <>
      <div className="space-y-2 px-4 py-3 text-sm">
        <HostPath label={t('dropFolderInput')} path={input} />
        <HostPath label={t('dropFolderOutput')} path={output} />
      </div>
      <SettingsRow compact title={master} footer={<p className="pb-3 text-xs text-muted-foreground">{t('dropFolderRisk')}</p>}>
        <Switch aria-label={master} checked={enabled} disabled={!!pending || !canToggleMaster}
          onCheckedChange={(next) => request({ kind: 'master', enabled: next, generation })} />
      </SettingsRow>
      <BtFileRuleEditor enabled={rulesEnabled} busy={!!pending} save={(patch) => void request({ kind: 'rules', patch })} />
      <SettingsRow compact title={bt} footer={paused ? <p className="pb-3 text-xs text-muted-foreground">{t(paused)}</p> : undefined}>
        <Switch aria-label={bt} checked={btEnabled} disabled={!!pending || !canToggle}
          onCheckedChange={(next) => next ? setConfirming(true) : request({ kind: 'bt', enabled: false, generation })} />
      </SettingsRow>
      {(pending?.kind === 'master' || pending?.kind === 'bt' || pending?.kind === 'rules') && <p role="status" className="px-4 py-2 text-sm">{t('dropFolderConfiguring')}</p>}
      <Dialog open={confirming} onOpenChange={setConfirming} size="sm" title={bt}
        footer={<ConfirmFooter cancelLabel={t('cancel')} okLabel={t('confirm')} okDisabled={!!pending || !canToggle} onCancel={() => setConfirming(false)}
          onOk={() => { setConfirming(false); void request({ kind: 'bt', enabled: true, generation }) }} />}>
        {t('dropFolderBtConfirm')}
      </Dialog>
      <div className="px-4 py-2"><Guide /></div>
    </>
  )
}

function TaskIdentity({ taskId }: { taskId: string }) {
  const t = useT()
  const [expanded, setExpanded] = useState(false)
  const label = t('dropFolderTask', { taskId })
  const copy = t('dropFolderCopyTask')
  return (
    <div className="flex min-w-0 items-center gap-1 text-xs text-muted-foreground">
      <button type="button" className="min-w-0 text-start hover:underline" title={label} aria-label={label}
        aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
        {expanded || taskId.length <= 8 ? <bdi className="select-text wrap-anywhere">{label}</bdi> : (
          <span className="flex min-w-0" dir="ltr">
            <span className="truncate">{t('dropFolderTask', { taskId: taskId.slice(0, -8) })}</span>
            <span className="shrink-0">{taskId.slice(-8)}</span>
          </span>
        )}
      </button>
      <Button variant="ghost" iconOnly icon={Copy} aria-label={copy} title={copy} onClick={async () => {
        if (await copyText(taskId)) toast.success(t('dropFolderCopied'))
        else { setExpanded(true); toast.error(t('dropFolderCopyFailed')) }
      }} />
    </div>
  )
}

function Rejection({ item, generation, pending, canRetry, request }: Pick<DropFolderProps, 'pending' | 'request'> & {
  item: DropFolderRejection
  generation: number
  canRetry: boolean
}) {
  const t = useT()
  const { taskId, revision, code } = item
  const source = sourceLabel(t, item)
  const retrying = pending?.kind === 'retry' && pending.taskId === taskId
  return (
    <li className="flex items-start gap-2 py-2">
      <div className="min-w-0 flex-1">
        {source && <bdi className="font-medium">{source}</bdi>}
        <p>{codeText(t, code)}</p>
        <TaskIdentity taskId={taskId} />
        {retrying && <p role="status">{t('dropFolderRetryPending', { taskId })}</p>}
      </div>
      <Button loading={retrying} disabled={!!pending || !canRetry} onClick={() => request({ kind: 'retry', taskId, revision, generation })}>
        {t('dropFolderRetry')}
      </Button>
    </li>
  )
}

function ResultList({ items }: { items: DropFolderResult[] }) {
  const t = useT()
  return (
    <ul className="max-h-60 space-y-1 overflow-y-auto">
      {items.map((item, index) => (
        <li key={index} className="flex flex-wrap gap-x-3">
          <bdi>{sourceLabel(t, item)}</bdi>
          <span className="text-muted-foreground">{codeText(t, item.code)}</span>
        </li>
      ))}
    </ul>
  )
}

function DropFolderResults({ status, globalBt, pending, request, paged }: DropFolderProps & { paged: boolean }) {
  const t = useT()
  const { scanId, scanning, created, duplicates, failed, waiting, results, rejections, nextBefore } = status
  const { canRetry } = btControls(status, globalBt)
  const { attention, routine } = splitResults(results)
  return (
    <div className="space-y-3 px-4 py-3 text-sm wrap-anywhere">
      <div role="status" className="space-y-1">
        <p className="font-medium">{scanId > 0 ? t('dropFolderSummary', { scanId, created, duplicates, failed, waiting }) : t('dropFolderNotScanned')}</p>
        {scanning && <p>{t('dropFolderScanning')}</p>}
        {scanId > 0 && <p className="text-xs text-muted-foreground">{t('dropFolderSummaryHint')}</p>}
      </div>
      {(rejections.length > 0 || paged) && <div>
        <h4 className="font-medium">{t('dropFolderRejections')}</h4>
        <ul className="max-h-80 divide-y divide-hairline overflow-y-auto">
          {rejections.map(item => <Rejection key={item.taskId} item={item} generation={status.generation} pending={pending} request={request} canRetry={canRetry} />)}
        </ul>
        <div className="flex flex-wrap gap-2">
          {paged && <Button loading={pending?.kind === 'first'} disabled={!!pending} onClick={() => request({ kind: 'first' })}>{t('dropFolderFirst')}</Button>}
          {nextBefore != null && <Button loading={pending?.kind === 'next'} disabled={!!pending} onClick={() => request({ kind: 'next', before: nextBefore })}>{t('dropFolderNext')}</Button>}
        </div>
      </div>}
      {results.length > 0 && <div className="space-y-2">
        <h4 className="font-medium">{t('dropFolderResults')}</h4>
        {attention.length > 0 && <ResultList items={attention} />}
        {routine.length > 0 && <details key={scanId}>
          <summary className="cursor-pointer py-1 text-primary">{t('dropFolderResultDetails')}</summary>
          <ResultList items={routine} />
        </details>}
      </div>}
    </div>
  )
}
