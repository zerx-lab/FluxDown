import { DownloadDiagnostics } from '../diagnostics/DownloadDiagnostics'
import { useT } from '../i18n'
import type { DiagnosticEditor } from '../lib/downloadDiagnostics'
import type { SelectionRequestDto } from '../lib/rpc'
import { QueueManagerDialog } from '../pages/downloads/dialogs/QueueManagerDialog'
import { focusSelection, getDialogsState } from '../pages/downloads/dialogs/store'
import { statusCodeLabel } from '../pages/downloads/table/text'
import { SettingsPage } from '../pages/settings/kit'
import { EnvironmentDiagnostics } from '../pages/settings/sections/doctor'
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
      <ProxySettings />
    </Dialog>
  )
}

const host = { statusCodeLabel, openSelection, Editor }

/** A caller-owned task must not expose host-wide diagnostics or a task picker. */
export function TaskDiagnosticSurface({ taskId, taskOwner }: { taskId: string; taskOwner: () => boolean }) {
  return <DownloadDiagnostics key={taskId} initialTaskId={taskId} taskOwner={taskOwner} {...host} />
}
export function DiagnosticSurface({ initialTaskId }: { initialTaskId?: string }) {
  const t = useT()
  return (
    <SettingsPage title={t('downloadDiagTitle')} description={t('webDiagDescription')}>
      <DownloadDiagnostics initialTaskId={initialTaskId} {...host} />
      <EnvironmentDiagnostics />
    </SettingsPage>
  )
}
