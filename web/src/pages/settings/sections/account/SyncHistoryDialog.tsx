// 变更记录：最近 100 条应用到本机的云端变更（不含值）；可撤销的一键撤销。

import { useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { SyncStatusDto } from '../../../../lib/rpc'
import { historyStore, useSyncStore } from '../../../../lib/syncData'
import { Badge, Button, Dialog, DialogFooter, Spinner, toast } from '../../../../ui'
import { accountErrorKey } from './errorText'
import { HISTORY_CHANGE_KEYS, keyText } from './syncScope'

export function SyncHistoryDialog({ open, sync, disabled, onClose }: { open: boolean; sync: SyncStatusDto; disabled: boolean; onClose: () => void }) {
  const t = useT()
  const { data } = useSyncStore(historyStore, sync, open)
  const [reverting, setReverting] = useState<string | null>(null)

  const revert = async (id: string) => {
    setReverting(id)
    try {
      await rpc.agent.sync.revert({ id })
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
    } finally {
      setReverting(null)
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => !next && onClose()}
      title={t('syncHistory')}
      size="lg"
      footer={
        <DialogFooter>
          <Button variant="primary" onClick={onClose}>
            {t('close')}
          </Button>
        </DialogFooter>
      }
    >
      {data === null ? (
        <div className="flex w-full justify-center py-6">
          <Spinner />
        </div>
      ) : data.length === 0 ? (
        <div className="w-full py-4 text-center text-sm text-muted-foreground">{t('syncHistoryEmpty')}</div>
      ) : (
        <ul className="flex max-h-96 w-full flex-col gap-2 overflow-y-auto pb-2">
          {data.map((entry) => {
            const text = keyText(entry.key, entry.label, t)
            const meta = [entry.deviceName, new Date(entry.atUnixMs).toLocaleString()].filter((part): part is string => !!part && part !== 'Invalid Date')
            return (
              <li key={entry.id} className="flex items-center gap-2">
                <Badge tone={entry.change === 'removed' ? 'destructive' : 'neutral'}>{t(HISTORY_CHANGE_KEYS[entry.change])}</Badge>
                <div className="flex min-w-0 flex-1 flex-col">
                  <span className="truncate text-sm text-foreground" title={text}>
                    {text}
                  </span>
                  <span className="truncate text-caption text-text-tertiary">{meta.join(' · ')}</span>
                </div>
                {entry.revertible ? (
                  <Button disabled={disabled || reverting !== null} loading={reverting === entry.id} onClick={() => void revert(entry.id)}>
                    {t('syncHistoryRevert')}
                  </Button>
                ) : null}
              </li>
            )
          })}
        </ul>
      )}
    </Dialog>
  )
}
