import { Download, Ellipsis, Upload } from 'lucide-react'
import { useLayoutEffect, useRef, useState } from 'react'
import { useT } from '../../i18n'
import { rpc, triggerDownload, useRpcSelector } from '../../lib/rpc'
import { CAPABILITY_AGENT_SUBSCRIPTION_TOOLS } from '../../lib/rpc/protocol'
import { ActionMenu, Button, ConfirmFooter, Dialog, Icon, Spinner } from '../../ui'
import { exportSubscriptions, importSubscriptions, previewSubscriptions, TransferTooLarge } from './transfer'
import type { TransferRow } from './transfer'

type Stage =
  | { kind: 'loading' }
  | { kind: 'error'; tooLarge: boolean }
  | { kind: 'export'; blob: Blob; count: number; omitted: number }
  | { kind: 'preview' | 'saving' | 'result'; rows: TransferRow[] }

const labels = {
  ready: 'rssTransferReady',
  duplicate: 'rssTransferDuplicate',
  invalid: 'rssTransferInvalid',
  imported: 'rssTransferImported',
} as const

function ImportList({ rows, done }: { rows: TransferRow[]; done: boolean }) {
  const t = useT()
  const counts = { ready: 0, imported: 0, duplicate: 0, invalid: 0 }
  for (const row of rows) counts[row.status]++
  return (
    <div className="space-y-3 text-sm">
      <p className="text-muted-foreground">{t('rssTransferWarning')}</p>
      <div role="status" className="flex flex-wrap gap-x-4 gap-y-1 font-medium tabular">
        {([done ? 'imported' : 'ready', 'duplicate', 'invalid'] as const).map((status) => (
          <span key={status}>{t(labels[status])} {counts[status]}</span>
        ))}
      </div>
      {!rows.length ? <p>{t('rssTransferEmpty')}</p> : null}
      <ol className="divide-y divide-border">
        {rows.map(({ status, source }, index) => (
          <li key={index} className="flex min-w-0 items-start gap-2 py-2 text-xs">
            <span className="text-text-tertiary tabular">{index + 1}.</span>
            <div className="min-w-0 flex-1">
              {source?.name ? <div dir="auto" title={source.name} className="truncate whitespace-pre font-medium">{source.name}</div> : null}
              {source ? <div dir="ltr" title={source.url} className="truncate text-muted-foreground">{source.url}</div> : null}
              {source?.includePattern ? <div className="truncate whitespace-pre" title={source.includePattern}>{t('rssIncludeLabel')} <bdi>{source.includePattern}</bdi></div> : null}
              {source?.excludePattern ? <div className="truncate whitespace-pre" title={source.excludePattern}>{t('rssExcludeLabel')} <bdi>{source.excludePattern}</bdi></div> : null}
            </div>
            <span className="max-w-1/2 text-right text-muted-foreground">{t(labels[status])}</span>
          </li>
        ))}
      </ol>
    </div>
  )
}

async function load(file: File | null, signal: AbortSignal): Promise<Stage> {
  if (file) return { kind: 'preview', rows: await previewSubscriptions(file, rpc.daemon.rss.transfer, signal) }
  const result = await rpc.daemon.rss.exportSources()
  signal.throwIfAborted()
  return { kind: 'export', blob: exportSubscriptions(result), count: result.count, omitted: result.omitted }
}

function TransferDialog({ file, close, onImported }: { file: File | null; close: () => void; onImported: () => void }) {
  const t = useT()
  const [stage, setStage] = useState<Stage>({ kind: 'loading' })
  const [attempt, setAttempt] = useState(0)
  const session = useRef<AbortController | null>(null)
  useLayoutEffect(() => {
    const controller = new AbortController()
    session.current = controller
    const { signal } = controller
    load(file, signal).then(
      (result) => { if (!signal.aborted) setStage(result) },
      (error) => { if (!signal.aborted) setStage({ kind: 'error', tooLarge: error instanceof TransferTooLarge }) },
    )
    return () => controller.abort()
  }, [file, attempt])

  const confirm = async () => {
    const signal = session.current?.signal
    if (!signal || signal.aborted) return
    try {
      if (stage.kind === 'export') {
        const url = URL.createObjectURL(stage.blob)
        try {
          triggerDownload(url, 'fluxdown-subscriptions.json')
          close()
        } finally {
          setTimeout(() => URL.revokeObjectURL(url), 10_000)
        }
      } else if (stage.kind === 'preview') {
        setStage({ kind: 'saving', rows: stage.rows })
        const rows = await importSubscriptions(stage.rows, rpc.daemon.rss.transfer)
        if (signal.aborted) return
        setStage({ kind: 'result', rows })
        if (rows.some((row) => row.status === 'imported')) onImported()
      } else if (stage.kind === 'error') {
        setStage({ kind: 'loading' })
        setAttempt((n) => n + 1)
      }
    } catch {
      if (!signal.aborted) setStage({ kind: 'error', tooLarge: false })
    }
  }

  const saving = stage.kind === 'saving'
  const finished = stage.kind === 'result' || (stage.kind === 'error' && stage.tooLarge)
  const disabled = stage.kind === 'loading' || saving || (stage.kind === 'export' && !stage.count)
    || (stage.kind === 'preview' && !stage.rows.some((row) => row.status === 'ready'))
  const title = !file ? 'rssTransferExport' : stage.kind === 'result' ? 'rssTransferImported' : 'rssTransferPreview'
  const action = stage.kind === 'error' ? 'rssEmptyRetry' : file ? 'rssTransferConfirm' : 'rssTransferExport'
  return (
    <Dialog open title={t(title)} onOpenChange={(open) => { if (!open && !saving) close() }} modalLocked={saving}
      footer={<ConfirmFooter okLabel={t(finished ? 'close' : action)} onOk={finished ? close : () => void confirm()}
        onCancel={close} cancelLabel={finished || saving ? null : undefined} okDisabled={disabled} loading={saving} />}>
      {stage.kind === 'loading' ? <div role="status" aria-busy="true" className="flex justify-center py-6"><Spinner /></div> : null}
      {stage.kind === 'error' ? <p role="alert" className="text-sm text-destructive">{t(stage.tooLarge ? 'rssTransferTooLarge' : 'rssTransferFailed')}</p> : null}
      {stage.kind === 'export' ? (
        <div className="space-y-3 text-sm">
          <p>{t('rssTransferExportWarning')}</p>
          <p className="flex flex-wrap gap-4 font-medium tabular">
            <span>{t('rssTransferCount')} {stage.count}</span><span>{t('rssTransferOmitted')} {stage.omitted}</span>
          </p>
          {!stage.count ? <p>{t('rssTransferEmpty')}</p> : null}
        </div>
      ) : null}
      {'rows' in stage ? <ImportList rows={stage.rows} done={stage.kind === 'result'} /> : null}
    </Dialog>
  )
}

interface TransferMenuProps {
  empty: boolean
  onImported: () => void
}

export function TransferMenu(props: TransferMenuProps) {
  const hello = useRpcSelector((state) => state.hello)
  if (!hello?.capabilities?.includes(CAPABILITY_AGENT_SUBSCRIPTION_TOOLS)) return null
  return <HostTransferMenu key={hello.instanceId} {...props} />
}

function HostTransferMenu({ empty, onImported }: TransferMenuProps) {
  const t = useT()
  const input = useRef<HTMLInputElement>(null)
  const [dialog, setDialog] = useState<{ file: File | null } | null>(null)
  return (
    <>
      <ActionMenu title={t('moreActions')} trigger={
        <Button variant="ghost" iconOnly aria-label={t('moreActions')} title={t('moreActions')} className="text-muted-foreground hover:text-foreground">
          <Icon icon={Ellipsis} size="md" />
        </Button>
      } entries={[
        { type: 'item', key: 'import', icon: Upload, label: t('rssTransferImport'), onSelect: () => input.current?.click() },
        { type: 'item', key: 'export', icon: Download, label: t('rssTransferExport'), disabled: empty, onSelect: () => setDialog({ file: null }) },
      ]} />
      <input ref={input} type="file" hidden accept=".json,application/json" onChange={(event) => {
        const file = event.currentTarget.files?.[0]
        event.currentTarget.value = ''
        if (file) setDialog({ file })
      }} />
      {dialog ? <TransferDialog file={dialog.file} close={() => setDialog(null)} onImported={onImported} /> : null}
    </>
  )
}
