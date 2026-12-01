// 把同步目录项从「本设备专属」改回同步时必须选以哪一侧为准（设计 §2.2）：
// 云端可能已有不同的值，静默按云端落地会无提示覆盖本机（如大对象 `proxy.rules`）。
// `useSyncToggle` 把「关闭 = 直接切换、开启 = 先问取向」收口成一处，范围树与插件详情共用。

import { useState } from 'react'
import type { ReactNode } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { SyncPrefer } from '../../../../lib/rpc'
import { Button, Dialog, DialogFooter, toast } from '../../../../ui'
import { accountErrorKey } from './errorText'
import type { ToggleRequest } from './syncScope'

/** 对话框里最多列出的项名数。 */
const MAX_LISTED_NAMES = 6

export interface SyncToggleRequest extends ToggleRequest {
  /** 受影响项的显示名（开启时列在对话框里）。 */
  names?: readonly string[]
}

export function useSyncToggle(): { toggle: (request: SyncToggleRequest) => void; dialog: ReactNode } {
  const t = useT()
  const [pending, setPending] = useState<SyncToggleRequest | null>(null)
  const [busy, setBusy] = useState(false)

  const apply = async (keys: string[], localOnly: boolean, prefer?: SyncPrefer) => {
    try {
      await rpc.agent.sync.setLocalOnly(prefer === undefined ? { keys, localOnly } : { keys, localOnly, prefer })
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
    }
  }

  const toggle = (request: SyncToggleRequest) => {
    if (request.keys.length === 0) return
    if (request.localOnly) void apply(request.keys, true)
    else setPending(request)
  }

  const choose = async (prefer: SyncPrefer) => {
    if (pending === null) return
    setBusy(true)
    await apply(pending.keys, false, prefer)
    setBusy(false)
    setPending(null)
  }

  const names = pending?.names ?? []
  const dialog = (
    <Dialog
      open={pending !== null}
      onOpenChange={(open) => {
        if (!open && !busy) setPending(null)
      }}
      title={t('syncPreferTitle')}
      description={t('syncPreferDesc')}
      size="sm"
      modalLocked={busy}
      footer={
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => setPending(null)}>
            {t('cancel')}
          </Button>
          <Button variant="outline" disabled={busy} onClick={() => void choose('cloud')}>
            {t('syncPreferCloud')}
          </Button>
          <Button variant="primary" disabled={busy} onClick={() => void choose('local')}>
            {t('syncPreferLocal')}
          </Button>
        </DialogFooter>
      }
    >
      {names.length > 0 ? (
        <ul className="flex w-full flex-col gap-0.5 pb-2 text-sm text-foreground">
          {names.slice(0, MAX_LISTED_NAMES).map((name) => (
            <li key={name} className="truncate">
              {name}
            </li>
          ))}
          {names.length > MAX_LISTED_NAMES ? <li className="text-muted-foreground">…</li> : null}
        </ul>
      ) : null}
    </Dialog>
  )

  return { toggle, dialog }
}
