import { useEffect, useState } from 'react'
import type { ReactNode } from 'react'
import { useT } from '../../../../i18n'
import type { TFunction } from '../../../../i18n'
import { copyText } from '../../../../lib/copy'
import { safeDiagnosticSummary, taskDisplayName } from '../../../../lib/downloadDiagnostics'
import { downloadGuidance, findingGuide, limitRate, validFinding, watchSampleExpiry } from '../../../../lib/downloadGuidance'
import type { GuidanceAction } from '../../../../lib/downloadGuidance'
import { useTasks, useTasksLoading } from '../../../../lib/rpc'
import type { DownloadDiagnosticFinding, DownloadDiagnosticReport, TaskDto } from '../../../../lib/rpc'
import { Button, Dialog, DialogFooter, Input, toast } from '../../../../ui'
import { statusCodeLabel } from '../../../downloads/table/text'

const PAGE_SIZE = 20

/** Reserve the suffix (including compound extensions), even when the name has no path separator. */
export function TaskName({ name }: { name: string }) {
  const chars = Array.from(name)
  const cut = chars.length > 18 ? chars.length - 12 : chars.length
  return (
    <bdi className="flex min-w-0 max-w-full whitespace-pre" title={name}>
      <span className="min-w-0 overflow-hidden text-ellipsis">{chars.slice(0, cut).join('')}</span>
      <span className="max-w-[55%] shrink-0 overflow-hidden text-ellipsis">{chars.slice(cut).join('')}</span>
    </bdi>
  )
}

export function TaskPicker({ choose, close }: { choose: (taskId?: string) => void; close: () => void }) {
  const t = useT()
  const tasks = useTasks()
  const loading = useTasksLoading()
  const [search, setSearch] = useState('')
  const [page, setPage] = useState(0)
  const query = search.trim().toLowerCase()
  const unnamed = t('webDiagUnnamed')
  const rows: TaskDto[] = []
  let skipped = 0
  if (!loading) {
    for (const task of tasks) {
      if (query && !taskDisplayName(task, unnamed).toLowerCase().includes(query)) continue
      if (skipped++ < PAGE_SIZE * page) continue
      rows.push(task)
      if (rows.length > PAGE_SIZE) break
    }
  }
  return (
    <Dialog open title={t('webDiagTask')} onOpenChange={close} footer={
      <DialogFooter>
        <Button disabled={!page || loading} onClick={() => setPage(page - 1)}>{t('progressWindowPrevious')}</Button>
        <Button disabled={rows.length <= PAGE_SIZE} onClick={() => setPage(page + 1)}>{t('progressWindowNext')}</Button>
      </DialogFooter>
    }>
      <Input type="search" value={search} placeholder={t('searchTasksPlaceholder')} aria-label={t('searchTasksPlaceholder')}
        onChange={(event) => { setSearch(event.target.value); setPage(0) }} />
      <Button className="my-2" onClick={() => choose()}>{t('downloadDiagEnvironment')}</Button>
      {!rows.length ? <p className="text-sm">{t(loading ? 'downloadDiag_tasksLoading' : 'webDiagEmpty')}</p> : null}
      {rows.slice(0, PAGE_SIZE).map((task) => (
        <button key={task.taskId} type="button" className="flex w-full min-w-0 flex-col gap-1 border-t border-hairline p-2 text-left text-sm hover:bg-row-hover"
          onClick={() => choose(task.taskId)}>
          <TaskName name={taskDisplayName(task, unnamed)} />
          <span className="text-xs text-muted-foreground">{statusCodeLabel(t, task.status)} · {Number(task.createdAt) > 0 ? new Date(Number(task.createdAt) * 1000).toLocaleString() : '—'}</span>
        </button>
      ))}
    </Dialog>
  )
}

const LEVEL = { error: 'doctorLevelError', warning: 'doctorLevelWarn', info: 'doctorLevelInfo', ok: 'doctorLevelOk', unknown: 'downloadDiagUnknown' }
const LAYER = { device: 'webDiagDeviceLayer', network: 'webDiagNetworkLayer', policy: 'webDiagPolicyLayer', task: 'webDiagTaskLayer', protocol: 'webDiagProtocolLayer' }

function findingText(t: TFunction, item: DownloadDiagnosticFinding) {
  const text = t(`downloadDiag_${item.code}`, typeof item.value === 'number' && Number.isFinite(item.value) && item.value >= 0 ? { value: item.value } : undefined)
  return text.includes('{value}') ? t('downloadDiagUnknown') : text
}

function exportSummary(summary: string) {
  try {
    const url = URL.createObjectURL(new Blob([summary], { type: 'text/plain;charset=utf-8' }))
    const anchor = document.createElement('a')
    try {
      anchor.href = url
      anchor.download = 'fluxdown-diagnostics.txt'
      anchor.setAttribute('data-fluxdown-skip', '1')
      document.body.append(anchor)
      anchor.click()
    } finally {
      anchor.remove()
      setTimeout(() => URL.revokeObjectURL(url), 10_000)
    }
  } catch {
    toast.key('webDiagShareFailed', 'error')
  }
}

export function DiagnosticReport({ report, received, actions, refresh }: {
  report: DownloadDiagnosticReport
  received: number
  actions: (action: GuidanceAction) => ReactNode
  refresh: () => void
}) {
  const t = useT()
  const [preview, setPreview] = useState(false)
  const summary = safeDiagnosticSummary(t, report)
  const [expired, setExpired] = useState<DownloadDiagnosticReport>()
  const task = report.taskId !== undefined
  const { guide, main, action, peers, sampled, limits, alerts } = downloadGuidance(report.findings, task, expired === report)
  useEffect(() => {
    if (!sampled || expired === report) return
    return watchSampleExpiry(received, () => setExpired(report))
  }, [report, received, sampled, expired])

  return (
    <div className="flex min-w-0 flex-col gap-3 text-sm [overflow-wrap:anywhere]">
      <div className="flex min-w-0 flex-col gap-2 rounded-md border border-hairline p-3">
        <h3 className="font-semibold" role="status">{t(`guideTitle_${guide}`)}</h3>
        {main && main !== peers && main.code !== 'btLimit' ? <p>{findingText(t, main)}</p> : null}
        {peers ? <p>{t('guidePeers', { value: peers.value! })}</p> : null}
        <div className="text-xs text-muted-foreground">{t('webDiagReceived', { time: new Date(received).toLocaleString() })}</div>
        <h4 className="font-medium">{t('guideNext')}</h4>
        <p>{t(`guideStep_${guide}`)}</p>
        <h4 className="font-medium">{t('guideVerify')}</h4>
        <p>{t(`guideCheck_${guide}`)}</p>
        <div className="flex min-w-0 flex-wrap gap-2">
          {actions(action)}
          <Button className="h-auto min-h-control max-w-full whitespace-normal py-1" onClick={refresh}>{t('guideRefresh')}</Button>
        </div>
      </div>
      {alerts.length ? <div className="flex min-w-0 flex-col gap-2">
        <h3 className="font-medium">{t('guideOther')}</h3>
        {alerts.map((item, index) => (
          <div key={index}>
            <p className={item.level === 'error' ? 'text-destructive' : item.level === 'warning' ? 'text-warning' : ''}>{findingText(t, item)}</p>
            {item.code !== 'tlsIgnored' ? <p>{t(`guideStep_${findingGuide(item)}`)}</p> : null}
          </div>
        ))}
      </div> : null}
      {limits.length ? <div className="flex min-w-0 flex-col gap-1">
        <h3 className="font-medium">{t('guideLimits')}</h3>
        {limits.map((item) => <p key={item.code}>{t(`guideLimit_${item.code}`, { value: limitRate(item) })}</p>)}
      </div> : null}
      <details className="min-w-0"><summary className="cursor-pointer">{t('guideDetails')}</summary>
        {report.findings.map((item, index) => validFinding(item, task) ? (
          <div className="flex min-w-0 flex-col gap-0.5 py-1" key={index}>
            <span className="text-xs text-muted-foreground">{t(LAYER[item.layer])} · {t(LEVEL[item.level])}</span>
            <p>{findingText(t, item)}</p>
            <div className="break-all font-mono text-xs">{item.code}{item.value !== undefined ? ` · ${item.value}` : ''}</div>
          </div>
        ) : <p key={index}>{t('downloadDiagUnknown')}</p>)}
      </details>
      <Button className="h-auto min-h-control max-w-full self-start whitespace-normal py-1" disabled={!summary} onClick={() => setPreview(true)}>{t('webDiagPreview')}</Button>
      {preview ? (
        <Dialog open title={t('webDiagPreview')} onOpenChange={() => setPreview(false)} footer={
          <DialogFooter className="flex-wrap">
            <Button onClick={async () => {
              if (await copyText(summary)) toast.key('doctorCopied', 'success')
              else toast.key('webDiagShareFailed', 'error')
            }}>{t('webDiagCopy')}</Button>
            <Button onClick={() => exportSummary(summary)}>{t('webDiagExport')}</Button>
          </DialogFooter>
        }>
          <pre className="select-text font-mono text-sm break-all whitespace-pre-wrap">{summary}</pre>
        </Dialog>
      ) : null}
    </div>
  )
}
