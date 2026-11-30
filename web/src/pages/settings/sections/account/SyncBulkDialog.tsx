// 以本机覆盖云端 / 以云端恢复本机：先 `dryRun` 取将改 / 将删清单，用户确认后才真正执行（设计 §2.7）。

import { useEffect, useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { SyncBulkPlanDto } from '../../../../lib/rpc'
import { Badge, ConfirmFooter, Dialog, Spinner, toast } from '../../../../ui'
import { accountErrorKey } from './errorText'
import { BULK_ACTION_KEYS, keyText } from './syncScope'

export type SyncBulkMode = 'overwriteCloud' | 'restoreFromCloud'

const TITLE_KEYS: Readonly<Record<SyncBulkMode, string>> = {
  overwriteCloud: 'syncOverwriteCloud',
  restoreFromCloud: 'syncRestoreFromCloud',
}

export function SyncBulkDialog({ mode, onClose }: { mode: SyncBulkMode | null; onClose: () => void }) {
  const t = useT()
  const [plan, setPlan] = useState<SyncBulkPlanDto | null>(null)
  const [applying, setApplying] = useState(false)

  useEffect(() => {
    setPlan(null)
    if (mode === null) return undefined
    let live = true
    rpc.agent.sync[mode]({ dryRun: true })
      .then((result) => {
        if (live) setPlan(result)
      })
      .catch((error: unknown) => {
        if (!live) return
        toast.key(accountErrorKey(error), 'error')
        onClose()
      })
    return () => {
      live = false
    }
    // onClose 由调用方以内联闭包传入；依赖 mode 即可：一次打开 = 一次 dryRun。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [mode])

  const apply = async () => {
    if (mode === null) return
    setApplying(true)
    try {
      await rpc.agent.sync[mode]({ dryRun: false })
      onClose()
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
    } finally {
      setApplying(false)
    }
  }

  const changes = plan?.changes ?? []
  return (
    <Dialog
      open={mode !== null}
      onOpenChange={(open) => {
        if (!open && !applying) onClose()
      }}
      title={mode === null ? '' : t(TITLE_KEYS[mode])}
      description={t('syncBulkConfirmTitle')}
      size="md"
      modalLocked={applying}
      footer={
        <ConfirmFooter
          okLabel={t('syncBulkConfirm')}
          intent="destructive"
          okDisabled={plan === null || changes.length === 0}
          loading={applying}
          onCancel={() => {
            if (!applying) onClose()
          }}
          onOk={() => void apply()}
        />
      }
    >
      {plan === null ? (
        <div className="flex w-full justify-center py-6">
          <Spinner />
        </div>
      ) : changes.length === 0 ? (
        <div className="w-full py-4 text-center text-sm text-muted-foreground">{t('syncBulkEmpty')}</div>
      ) : (
        <ul className="flex max-h-80 w-full flex-col gap-1 overflow-y-auto pb-2">
          {changes.map((change, index) => (
            <li key={`${change.key}-${index}`} className="flex items-center gap-2">
              <Badge tone={change.action === 'delete' ? 'destructive' : 'neutral'}>{t(BULK_ACTION_KEYS[change.action])}</Badge>
              <span className="min-w-0 flex-1 truncate text-sm text-foreground" title={keyText(change.key, change.label, t)}>
                {keyText(change.key, change.label, t)}
              </span>
            </li>
          ))}
        </ul>
      )}
    </Dialog>
  )
}
