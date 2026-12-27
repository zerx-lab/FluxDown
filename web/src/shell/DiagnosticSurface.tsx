import { DownloadDiagnostics } from '../diagnostics/DownloadDiagnostics'
import { useT } from '../i18n'
import type { DiagnosticEditor } from '../lib/downloadDiagnostics'
import type { SelectionRequestDto } from '../lib/rpc'
import { QueueManagerDialog } from '../pages/downloads/dialogs/QueueManagerDialog'
import { focusSelection, getDialogsState } from '../pages/downloads/dialogs/store'
import { statusCodeLabel } from '../pages/downloads/table/text'
import { EnvironmentDiagnostics } from '../pages/settings/sections/doctor/EnvironmentDiagnostics'
import { ProxySettings } from '../pages/settings/sections/proxy'
import { Button, Dialog, DialogFooter } from '../ui'

function openSelection(request: SelectionRequestDto, current: () => boolean) {
  focusSelection({ request, current })
  return () => {
    if (getDialogsState().focusedSelection?.current === current) focusSelection(null)
  }
}

function Editor({ editor, onClose }: { editor: DiagnosticEditor; onClose: () => void }) {
  const t = useT()
  if (editor.kind === 'queue') return <QueueManagerDialog initialQueueId={editor.queueId} onClose={onClose} />
  return (
    <Dialog open size="xl" title={t('proxySettings')} onOpenChange={onClose} footer={<DialogFooter><Button onClick={onClose}>{t('back')}</Button></DialogFooter>}>
      <ProxySettings embedded />
    </Dialog>
  )
}

const host = { statusCodeLabel, openSelection, Editor }

/** A caller-owned task must not expose host-wide diagnostics or a task picker. */
export function TaskDiagnosticSurface({ taskId, taskOwner }: { taskId: string; taskOwner: () => boolean }) {
  return <DownloadDiagnostics key={taskId} initialTaskId={taskId} taskOwner={taskOwner} {...host} />
}

/** 整台主机的下载诊断（可在其中选任务）。 */
export function HostDiagnostics({ initialTaskId }: { initialTaskId?: string }) {
  return <DownloadDiagnostics initialTaskId={initialTaskId} {...host} />
}

/** 任务失败处「诊断」打开的对话框内容；设置页的同一组内容见 `DoctorSettings`。 */
export function DiagnosticSurface({ initialTaskId }: { initialTaskId: string }) {
  const t = useT()
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <p className="text-xs text-muted-foreground">{t('webDiagDescription')}</p>
      <HostDiagnostics initialTaskId={initialTaskId} />
      <details>
        <summary className="cursor-pointer py-2 text-sm font-medium">{t('webDiagOther')}</summary>
        <div className="flex flex-col gap-6">
          <EnvironmentDiagnostics />
        </div>
      </details>
    </div>
  )
}
