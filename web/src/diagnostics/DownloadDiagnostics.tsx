import { useLayoutEffect, useMemo, useRef, useState } from 'react'
import { ChevronDown } from 'lucide-react'
import type { ComponentType } from 'react'
import { useT } from '../i18n'
import type { TFunction } from '../i18n'
import { editorStillOwned, openDiagnosticEditor, recheckBaseline, recheckMessage, recheckOutcome, reviewProjection, taskDisplayName } from '../lib/downloadDiagnostics'
import type { DiagnosticEditor } from '../lib/downloadDiagnostics'
import type { GuidanceAction } from '../lib/downloadGuidance'
import { DiagnosticSession } from '../lib/diagnosticSession'
import type { DiagnosticState } from '../lib/diagnosticSession'
import { CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS, hasSelectionDeadline, retryConnection, rpcStore, shallowEqual, subscribeServiceEvents, useRpcSelector } from '../lib/rpc'
import type { DownloadDiagnosticCheck, DownloadDiagnosticFinding, SelectionRequestDto } from '../lib/rpc'
import { Button, CheckRow, Dialog, DialogFooter } from '../ui'
import { DiagnosticReport, TaskName, TaskPicker } from './DiagnosticReport'

const CHECKS: Record<DownloadDiagnosticCheck, string> = {
  directory: 'webDiagDirectory', current: 'webDiagCurrent', direct: 'webDiagDirect',
}

type Destination = 'picker' | 'deep' | DiagnosticEditor | { kind: 'opening'; target: DiagnosticEditor['kind']; current: () => boolean }

type DiagnosticProps = (
  | { initialTaskId?: string; taskOwner?: undefined }
  | { initialTaskId: string; taskOwner: () => boolean }
) & {
  statusCodeLabel: (t: TFunction, status: number) => string
  openSelection: (request: SelectionRequestDto, current: () => boolean) => () => void
  Editor: ComponentType<{ editor: DiagnosticEditor; onClose: () => void }>
}

export function DownloadDiagnostics({ initialTaskId, taskOwner, statusCodeLabel, openSelection, Editor }: DiagnosticProps) {
  const t = useT()
  // A fresh scope also clears the projection's pinned queue rank for the same task.
  const [scope, setScope] = useState(() => ({ taskId: initialTaskId }))
  const { taskId } = scope
  const [removed, setRemoved] = useState(false)
  const [createdAt, setCreatedAt] = useState<string>()
  const [destination, setDestination] = useState<Destination>()
  const [chosenCheck, setChosenCheck] = useState<DownloadDiagnosticCheck>()
  const [state, setState] = useState<DiagnosticState>({ phase: 'loading' })
  const [recheck, setRecheck] = useState<{ outcome: string; previous: DownloadDiagnosticFinding }>()
  const previous = useRef<DownloadDiagnosticFinding | undefined>(undefined)
  const previousDirectory = useRef<string | undefined>(undefined)
  const session = useRef<DiagnosticSession | undefined>(undefined)
  const { select, watch, pending } = useMemo(() => reviewProjection(scope.taskId), [scope])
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

  const releaseSelection = useRef<(() => void) | undefined>(undefined)
  useLayoutEffect(() => () => {
    releaseSelection.current?.()
    releaseSelection.current = undefined
  }, [report])

  useLayoutEffect(() => {
    setDestination((current) => {
      if (!context?.connected) return undefined
      if (current === 'picker') return current
      return available && typeof current === 'object' && current.kind !== 'opening' && editorStillOwned(current, context)
        ? current : undefined
    })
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
      if (!taskOwner && taskId !== undefined) setScope({ taskId: undefined })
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
      setScope((current) => ({ taskId: current.taskId }))
    }
    let invalidates = watch(context, rpcStore.peek())
    // A different scope can replace a scheduled report after the rank changed silently.
    if (!shallowEqual(select(rpcStore.getPublished()), context)) {
      setScope((current) => ({ taskId: current.taskId }))
      return
    }
    const currentScope = () => (!taskOwner || taskOwner()) && shallowEqual(select(rpcStore.peek()), context)
    const active = new DiagnosticSession(taskId, currentScope, (next) => {
      setState(next)
      if (!next.report) setRecheck(undefined)
      if (next.phase === 'cancelling') previous.current = undefined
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
      }
    })
    session.current = active
    queueMicrotask(() => void active.snapshot())
    const unsubscribe = subscribeServiceEvents(({ event }) => {
      if (!invalidates(event)) return
      const daemon = event.service === 'daemon' ? event.event : event.event.type === 'daemon' ? event.event.data : undefined
      if (taskId && ((daemon?.type === 'taskDeleted' && daemon.data.taskId === taskId)
        || (daemon?.type === 'tasksDeleted' && daemon.data.taskIds.includes(taskId)))) setRemoved(true)
      // The projection may coalesce several frames. A fresh scope also covers A → B → A.
      invalidate()
    })
    return () => {
      unsubscribe()
      session.current = undefined
      active.dispose()
    }
  }, [context, watch, pending, select, taskId, available, missing, taskOwner, t])

  useLayoutEffect(() => {
    if (typeof destination !== 'object' || destination.kind !== 'opening') return
    setDestination(available ? openDiagnosticEditor(destination.target, context, destination.current) : undefined)
  }, [destination, context, available])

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
    if (taskId === next && !missing) {
      if (!report && !busy) refresh()
      return
    }
    setCreatedAt(undefined)
    setRemoved(false)
    previous.current = undefined
    setScope({ taskId: next })
  }
  const availableChecks = report ? (Object.keys(CHECKS) as DownloadDiagnosticCheck[]).filter((check) => report.checks.includes(check)) : []
  const taskName = taskDisplayName({ fileName: context.fileName ?? '' }, t('webDiagUnnamed'))
  const actions = (action: GuidanceAction) => {
    if (!report || !context.connected || !taskId || !context.createdAt || phase !== 'ready') return null
    const request = context.selection
    const current = () => !!session.current?.owns(report) && (action !== 'selection' ||
      (!!request && (!hasSelectionDeadline(request) || request.deadlineUnixMs > Date.now())))
    const style = 'min-h-control h-auto max-w-full whitespace-normal py-1'
    if (action === 'selection' && request?.requestId) {
      return <Button className={style} variant="primary" onClick={() => {
        if (!current()) return
        releaseSelection.current = openSelection(request, current)
      }}>{t('webDiagSelection')}</Button>
    }
    if (action === 'queue' && context.queueId && context.policy !== 'absent') {
      return <Button className={style} variant="primary" onClick={() => {
        if (current()) setDestination({ kind: 'opening', target: 'queue', current })
      }}>{t('webDiagQueue')}</Button>
    }
    if (action === 'settings') {
      return <Button className={style} variant="primary" onClick={() => {
        if (current()) setDestination({ kind: 'opening', target: 'proxy', current })
      }}>{t('proxySettings')}</Button>
    }
    return null
  }
  const editor = available && typeof destination === 'object' && destination.kind !== 'opening' && editorStillOwned(destination, context)
    ? destination : undefined

  return (
    <section className="flex min-w-0 flex-col gap-3 text-sm [overflow-wrap:anywhere]">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <span className="text-xs text-muted-foreground">{t('webDiagHost')}</span>
        <bdi className="min-w-0 truncate whitespace-pre" title={host}>{host}</bdi>
      </div>
      <div className="flex min-w-0 flex-wrap gap-2 [&>button]:h-auto [&>button]:min-h-control [&>button]:max-w-full [&>button]:whitespace-normal [&>button]:py-1">
        {taskOwner ? <TaskName name={missing ? t('webDiagTask') : taskName} /> : <>
          <Button icon={ChevronDown} title={t('webDiagTask')} className="min-w-0 max-w-full shrink" disabled={!context.connected || context.loading || !supported} onClick={() => setDestination('picker')}>
            {taskId ? <TaskName name={missing ? t('webDiagTask') : taskName} /> : t('downloadDiagEnvironment')}
          </Button>
          {taskId ? <Button variant="ghost" onClick={() => choose()}>{t('downloadDiagEnvironment')}</Button> : null}
        </>}
        {!report ? <Button disabled={!available || busy} loading={available && phase === 'loading'} onClick={refresh}>{t('downloadDiagQuick')}</Button> : null}
        {availableChecks.length ? <Button disabled={!available || phase !== 'ready' || !context.connected} onClick={() => {
          if (report && session.current?.owns(report)) { setChosenCheck(undefined); setDestination('deep') }
        }}>{t('downloadDiagDeep')}</Button> : null}
      </div>
      {taskId && !missing && context.fileName ? <details className="min-w-0"><summary className="cursor-pointer text-xs">{t('colFileName')}</summary><bdi className="break-all whitespace-pre-wrap">{taskName}</bdi></details> : null}
      {!supported ? <p role="status">{t('webDiagUnavailable')}</p> : context.loading ? <p role="status">{t('downloadDiag_tasksLoading')}</p> : missing ? <p role="alert">{t('webDiagMissing')}</p> : null}
      {!context.connected && !report ? <p role="alert">{t('downloadDiag_hostOffline')}</p> : null}
      {available ? <>
        <div role="status" className="flex flex-col gap-1 empty:hidden">
          {busy && phase !== 'confirming' ? <span>{t('doctorRunning')}</span> : null}
          {state.notice ? <span>{t(state.notice)}</span> : null}
          {recheck && phase !== 'loading' ? (
            <span>{recheckMessage(t, recheck.outcome, recheck.previous)}</span>
          ) : null}
        </div>
        {report && state.received !== undefined ? (
          <DiagnosticReport key={report.reportId} report={report} received={state.received} actions={actions}
            refresh={() => { if (session.current?.owns(report)) refresh() }} />
        ) : null}
      </> : null}
      {destination === 'picker' ? <TaskPicker choose={choose} close={close} statusCodeLabel={statusCodeLabel} /> : null}
      {editor ? <Editor editor={editor} onClose={refresh} /> : null}
      {destination === 'deep' && report && session.current?.owns(report) ? (
        <Dialog open title={t('downloadDiagDeep')} onOpenChange={close} footer={<DialogFooter>
          <Button onClick={close}>{t('cancel')}</Button>
          <Button variant="primary" disabled={!chosenCheck} onClick={() => {
            if (chosenCheck && report && session.current?.owns(report)) { close(); void session.current.plan(chosenCheck) }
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
