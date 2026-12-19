import { useLocation, useRouter } from '@tanstack/react-router'
import { createContext, useCallback, useContext, useState } from 'react'
import type { ReactNode } from 'react'
import { useT } from '../../../i18n'
import { randomUuid } from '../../../lib/uuid'
import { Button, Dialog, DialogFooter } from '../../../ui'
import { DoctorSettings } from '../../settings/sections/doctor'

const OpenDiagnostic = createContext<((taskId: string) => void) | null>(null)

export function useDiagnose() {
  const open = useContext(OpenDiagnostic)
  if (!open) throw new Error('Missing DiagnosticOverlay')
  return open
}

/** Keep the list, selection and detail tab mounted. History contains only a transient marker, never a task ID or report. */
export function DiagnosticOverlay({ children }: { children: ReactNode }) {
  const t = useT()
  const router = useRouter()
  const hash = useLocation({ select: (location) => location.hash })
  const [entry, setEntry] = useState<{ hash: string; taskId: string }>()
  const open = useCallback((taskId: string) => {
    const hash = `diagnose-${randomUuid()}`
    setEntry({ taskId, hash })
    void router.navigate({ to: '/', hash, resetScroll: false, hashScrollIntoView: false })
  }, [router])
  const back = () => router.history.back()
  return (
    <OpenDiagnostic.Provider value={open}>
      {children}
      {entry && hash === entry.hash ? (
        <Dialog open size="xl" title={t('downloadDiagTitle')} onOpenChange={back}
          footer={<DialogFooter><Button onClick={back}>{t('back')}</Button></DialogFooter>}>
          <DoctorSettings initialTaskId={entry.taskId} />
        </Dialog>
      ) : null}
    </OpenDiagnostic.Provider>
  )
}

export function FailureDiagnosis({ taskId }: { taskId: string }) {
  const t = useT()
  const diagnose = useDiagnose()
  return (
    <button type="button" data-no-sweep className="shrink-0 text-primary underline coarse:min-h-touch"
      onDoubleClick={(event) => event.stopPropagation()}
      onClick={(event) => { event.stopPropagation(); diagnose(taskId) }}>
      {t('webDiagDiagnose')}
    </button>
  )
}
