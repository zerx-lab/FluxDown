import { useLayoutEffect, useMemo, useRef, useState } from 'react'
import { ChevronDown } from 'lucide-react'
import { useT } from '../../../../i18n'
import { diagnosticSettings, knownFinding, recheckBaseline, recheckMessage, recheckOutcome, reviewProjection, taskDisplayName } from '../../../../lib/downloadDiagnostics'
import { DiagnosticSession } from '../../../../lib/diagnosticSession'
import type { DiagnosticState } from '../../../../lib/diagnosticSession'
import { CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS, MAIN_QUEUE_ID, TASK_STATUS, retryConnection, rpcStore, shallowEqual, subscribeServiceEvents, useRpcSelector } from '../../../../lib/rpc'
import type { DownloadDiagnosticCheck, DownloadDiagnosticFinding } from '../../../../lib/rpc'
import { Button, CheckRow, Dialog, DialogFooter } from '../../../../ui'
import { focusSelection } from '../../../downloads/dialogs/store'
import { QueueManagerDialog } from '../../../downloads/dialogs/QueueManagerDialog'
import { isBrowserOnlyUrl } from '../../../downloads/model/task'
import { DownloadSettings } from '../download'
import { ProxySettings } from '../proxy'
import { DiagnosticReport, TaskName, TaskPicker } from './DiagnosticReport'

const CHECKS: Record<DownloadDiagnosticCheck, string> = {
  directory: 'webDiagDirectory', current: 'webDiagCurrent', direct: 'webDiagDirect',
}

type Destination = 'download' | 'proxy' | 'queue' | 'retry' | 'picker' | 'deep'

export function DownloadDiagnostics({ initialTaskId, showEnvironment }: { initialTaskId?: string; showEnvironment: () => void }) {
  const t = useT()
  const [taskId, setTaskId] = useState(initialTaskId)
  const [removed, setRemoved] = useState(false)
  const [createdAt, setCreatedAt] = useState<string>()
  const [destination, setDestination] = useState<Destination>()
  const [chosenCheck, setChosenCheck] = useState<DownloadDiagnosticCheck>()
  const [state, setState] = useState<DiagnosticState>({ phase: 'loading' })
  const [recheck, setRecheck] = useState<{ outcome: string; previous: DownloadDiagnosticFinding }>()
  const [revision, setRevision] = useState(0)
  const previous = useRef<DownloadDiagnosticFinding | undefined>(undefined)
  const previousDirectory = useRef<string | undefined>(undefined)
  const session = useRef<DiagnosticSession | undefined>(undefined)
  const { select, watch, pending } = useMemo(() => reviewProjection(taskId), [taskId, revision])
  const context = useRpcSelector(select, shallowEqual)
  const instance = useRef(context?.hello.instanceId)
  const host = context?.session?.device.name || window.location.host
  const supported = context?.hello.capabilities?.includes(CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS)
  const missing = taskId !== undefined && context?.connected && !context.loading &&
    (removed || context.status === undefined || (createdAt !== undefined && createdAt !== context.createdAt))
  const available = supported && !context?.loading && !missing
  const { report, phase, plan } = state
  const busy = phase !== 'ready' && phase !== 'failed'
  const check = plan?.checks[0]

  useLayoutEffect(() => {
    setDestination((current) => context?.connected && (current === 'picker' || current === 'queue' || current === 'download' || current === 'proxy') ? current : undefined)
    setState({ phase: 'loading' })
    setRecheck(undefined)
    if (!context) {
      previous.current = undefined
      return
    }
    if (instance.current !== undefined && instance.current !== context.hello.instanceId) {
      previous.current = undefined
      setCreatedAt(undefined)
      setRemoved(false)
      setTaskId(undefined)
      setDestination(undefined)
      instance.current = context.hello.instanceId
      if (taskId !== undefined) return
    }
    instance.current = context.hello.instanceId
    if (missing) {
      setRemoved(true)
      previous.current = undefined
    }
    if (!available) return
    if (taskId && context.connected) setCreatedAt(context.createdAt)
    if (previous.current?.code === 'directoryFailed' && previousDirectory.current !== context.destination) previous.current = undefined
    previousDirectory.current = context.destination
    const invalidate = () => {
      active.dispose()
      setRevision((revision) => revision + 1)
    }
    let invalidates = watch(context, rpcStore.peek())
    // A different scope can replace a scheduled report after the rank changed silently.
    if (!shallowEqual(select(rpcStore.getPublished()), context)) {
      setRevision((revision) => revision + 1)
      return
    }
    const active = new DiagnosticSession(taskId, () => shallowEqual(select(rpcStore.peek()), context), (next) => {
      setState(next)
      if (next.phase === 'loading' || next.phase === 'running') {
        invalidates = pending(context, rpcStore.peek())
      } else if (next.phase === 'ready' && next.report) {
        const { findings } = next.report
        const current = rpcStore.peek()
        invalidates = watch(context, current, findings)
        if (!shallowEqual(select(current), context)) return invalidate()
        if (next.notice) return
        setRecheck(previous.current ? { outcome: recheckOutcome(previous.current, findings), previous: previous.current } : undefined)
        previous.current = recheckBaseline(t, previous.current, findings)
      } else if (next.phase === 'failed' && previous.current) setRecheck({ outcome: 'webDiagUnverified', previous: previous.current })
    })
    session.current = active
    queueMicrotask(() => void active.snapshot())
    const unsubscribe = subscribeServiceEvents(({ event }) => {
      if (!invalidates(event)) return
      const daemon = event.service === 'daemon' ? event.event : event.event.type === 'daemon' ? event.event.data : undefined
      if (taskId && ((daemon?.type === 'taskDeleted' && daemon.data.taskId === taskId)
        || (daemon?.type === 'tasksDeleted' && daemon.data.taskIds.includes(taskId)))) setRemoved(true)
      // The projection may coalesce several frames. A new revision also covers A → B → A.
      invalidate()
    })
    return () => {
      unsubscribe()
      session.current = undefined
      active.dispose()
    }
  }, [context, watch, pending, select, taskId, available, missing, revision, t])

  if (!context) return (
    <div role="alert" className="flex flex-wrap items-center gap-2 text-sm">
      <p>{t('webDiagOffline')}</p>
      <Button onClick={retryConnection}>{t('webRetry')}</Button>
    </div>
  )

  const close = () => setDestination(undefined)
  const refresh = () => { close(); void session.current?.snapshot() }
  const choose = (next?: string) => {
    close()
    if (taskId === next && !missing) return
    setCreatedAt(undefined)
    setRemoved(false)
    previous.current = undefined
    setTaskId(next)
  }
  const action = report?.findings.find((item) => item.action && knownFinding(t, item.code)
    && (item.level === 'error' || item.level === 'warning' || item.level === 'info'))
  const availableChecks = report ? (Object.keys(CHECKS) as DownloadDiagnosticCheck[]).filter((check) => report.checks.includes(check)) : []
  const taskName = taskDisplayName({ fileName: context.fileName ?? '' }, t('webDiagUnnamed'))
  const canRetry = (context.status === TASK_STATUS.error || context.status === TASK_STATUS.paused) && !isBrowserOnlyUrl(context.url)
  const actions = () => {
    if (phase !== 'ready' || !action || (!context.connected && action.action !== 'environment')) return null
    switch (action.action) {
      case 'queue': return <Button onClick={() => setDestination('queue')}>{t('webDiagQueue')}</Button>
      case 'settings': return <Button onClick={() => setDestination(diagnosticSettings(action.code))}>{t('settings')}</Button>
      case 'environment': return <Button onClick={showEnvironment}>{t('webDiagOther')}</Button>
      case 'retry': return canRetry ? <Button onClick={() => setDestination('retry')}>{t('mobileRetry')}</Button> : null
      case 'selection': return <Button onClick={() => {
        const request = context.selection
        if (!request || select(rpcStore.peek())?.selection?.requestId !== request.requestId) return refresh()
        focusSelection(request.requestId)
      }}>{t('webDiagSelection')}</Button>
    }
  }

  return (
    <section className="flex min-w-0 flex-col gap-3 text-sm">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <span className="text-xs text-muted-foreground">{t('webDiagHost')}</span>
        <bdi className="min-w-0 truncate whitespace-pre" title={host}>{host}</bdi>
      </div>
      <div className="flex min-w-0 flex-wrap gap-2">
        <Button icon={ChevronDown} title={t('webDiagTask')} className="min-w-0 max-w-full shrink" disabled={!context.connected || context.loading || !supported} onClick={() => setDestination('picker')}>
          {taskId ? <TaskName name={missing ? t('webDiagTask') : taskName} /> : t('downloadDiagEnvironment')}
        </Button>
        {taskId ? <Button variant="ghost" onClick={() => choose()}>{t('downloadDiagEnvironment')}</Button> : null}
        <Button variant="primary" disabled={!available || busy} loading={available && phase === 'loading'} onClick={refresh}>{t('downloadDiagQuick')}</Button>
        <Button disabled={!available || phase !== 'ready' || !context.connected} onClick={() => { setChosenCheck(undefined); setDestination('deep') }}>{t('downloadDiagDeep')}</Button>
      </div>
      {taskId && !missing && context.fileName ? <details className="min-w-0"><summary className="cursor-pointer text-xs">{t('colFileName')}</summary><bdi className="break-all whitespace-pre-wrap">{taskName}</bdi></details> : null}
      {!supported ? <p role="status">{t('webDiagUnavailable')}</p> : context.loading ? <p role="status">{t('downloadDiag_tasksLoading')}</p> : missing ? <p role="alert">{t('webDiagMissing')}</p> : null}
      {!context.connected ? <p role="alert">{t('downloadDiag_hostOffline')}</p> : null}
      {available ? <>
        <div role="status" className="flex flex-col gap-1 empty:hidden">
          {busy && phase !== 'confirming' ? <span>{t('doctorRunning')}</span> : null}
          {state.notice ? <span>{t(state.notice)}</span> : null}
          {recheck && phase !== 'loading' ? (
            <span>{recheckMessage(t, recheck.outcome, recheck.previous)}</span>
          ) : null}
        </div>
        {report && state.received ? <>
          <div className="flex flex-wrap gap-2">
            {actions()}
            <Button disabled={busy} onClick={refresh}>{t('webDiagRecheck')}</Button>
          </div>
          <DiagnosticReport key={report.reportId} report={report} received={state.received} />
        </> : null}
      </> : null}
      {destination === 'picker' ? <TaskPicker choose={choose} close={close} /> : null}
      {destination === 'queue' ? <QueueManagerDialog initialQueueId={context.queueId || MAIN_QUEUE_ID} onClose={refresh} /> : null}
      {destination === 'download' || destination === 'proxy' ? (
        <Dialog open size="xl" title={t('settings')} onOpenChange={refresh} footer={<DialogFooter><Button onClick={refresh}>{t('back')}</Button></DialogFooter>}>
          {destination === 'download' ? <DownloadSettings /> : <ProxySettings />}
        </Dialog>
      ) : null}
      {destination === 'retry' && canRetry ? (
        <Dialog open title={t('mobileRetry')} onOpenChange={close} footer={<DialogFooter>
          <Button onClick={close}>{t('cancel')}</Button>
          <Button variant="primary" onClick={() => { close(); void session.current?.retry() }}>{t('confirm')}</Button>
        </DialogFooter>}>
          <TaskName name={taskName} />
          <p className="my-2 text-sm">{t('webDiagRetryEffect')}</p>
          {context.method ? <p className="break-all text-warning">{t('postReplayConfirmDesc', { method: context.method })}</p> : null}
        </Dialog>
      ) : null}
      {destination === 'deep' ? (
        <Dialog open title={t('downloadDiagDeep')} onOpenChange={close} footer={<DialogFooter>
          <Button onClick={close}>{t('cancel')}</Button>
          <Button variant="primary" disabled={!chosenCheck} onClick={() => {
            if (chosenCheck) { close(); void session.current?.plan(chosenCheck) }
          }}>{t('progressWindowNext')}</Button>
        </DialogFooter>}>
          <div className="flex flex-col items-start gap-2 py-2">
            {!availableChecks.length ? <p>{t('webDiagNoChecks')}</p> : null}
            {availableChecks.map((item) => (
              <CheckRow key={item} checked={chosenCheck === item} onCheckedChange={(enabled) => setChosenCheck(enabled ? item : undefined)}>
                {t(CHECKS[item])}
              </CheckRow>
            ))}
          </div>
        </Dialog>
      ) : null}
      {plan && check ? (
        <Dialog open persistent title={t(CHECKS[check])} onOpenChange={() => void session.current?.cancel()} footer={<DialogFooter>
          <Button onClick={() => void session.current?.cancel()}>{t('cancel')}</Button>
          <Button variant="primary" loading={phase === 'running'} onClick={() => void session.current?.run()}>{t('confirm')}</Button>
        </DialogFooter>}>
          <div className="flex flex-col gap-2 text-sm">
            <bdi className="break-all whitespace-pre-wrap">{host}</bdi>
            <bdi className="select-text break-all whitespace-pre-wrap">{plan.target}</bdi>
            <p>{t(check === 'directory' ? 'webDiagDirectoryEffect' : 'webDiagNetworkEffect')}</p>
            {check === 'direct' ? <p className="text-warning">{t('webDiagDirectEffect')}</p> : null}
          </div>
        </Dialog>
      ) : null}
    </section>
  )
}
