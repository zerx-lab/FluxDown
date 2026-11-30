// 待处理：缺凭据的新成员（补填后创建）、等待授权的插件、缺插件的订阅、待确认的新成员与批量删除。
// 每类可执行的动作见 `syncScope.ts::pendingActions`；动作经 `acceptPending` / `dismissPending` 提交。

import { useEffect, useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { SyncPendingDto, SyncStatusDto } from '../../../../lib/rpc'
import { pendingStore, useSyncStore } from '../../../../lib/syncData'
import { Badge, Button, Dialog, DialogFooter, Spinner, toast } from '../../../../ui'
import { accountErrorKey, fillErrorField } from './errorText'
import { SyncFillForm } from './SyncFillDialog'
import { PENDING_ACTION_KEYS, PENDING_LABEL_KEYS, acceptParams, keyText, pendingActions } from './syncScope'
import type { CredentialValues, PendingAction } from './syncScope'

/** 批量删除项最多列出的成员名数。 */
const MAX_LISTED_MEMBERS = 8

function PendingRow({
  item,
  busy,
  disabled,
  filling,
  onAction,
  onFill,
  onCancelFill,
  errorField,
}: {
  item: SyncPendingDto
  busy: boolean
  disabled: boolean
  filling: boolean
  onAction: (item: SyncPendingDto, action: PendingAction, values?: CredentialValues) => void
  onFill: () => void
  onCancelFill: () => void
  errorField: string | null
}) {
  const t = useT()
  const text = keyText(item.key, item.label, t)
  const members = item.members ?? []
  return (
    <li className="flex w-full flex-col gap-1 rounded-md border border-hairline p-2">
      <div className="flex items-center gap-2">
        <Badge tone="warning">{t(PENDING_LABEL_KEYS[item.kind])}</Badge>
        <span className="min-w-0 flex-1 truncate text-sm font-medium text-foreground" title={text}>
          {text}
        </span>
      </div>
      {item.sourceDevice ? <div className="truncate text-xs text-muted-foreground">{t('syncPendingFrom', { device: item.sourceDevice })}</div> : null}
      {members.length > 0 ? (
        <ul className="flex flex-col text-xs text-muted-foreground">
          {members.slice(0, MAX_LISTED_MEMBERS).map((name, index) => (
            <li key={`${name}-${index}`} className="truncate" title={name}>
              {name}
            </li>
          ))}
          {members.length > MAX_LISTED_MEMBERS ? <li>…</li> : null}
        </ul>
      ) : null}
      {filling ? (
        <SyncFillForm item={item} busy={busy} disabled={disabled} errorField={errorField} onSubmit={(values, action) => onAction(item, action, values)} onCancel={onCancelFill} />
      ) : (
        <div className="flex flex-wrap justify-end gap-2 pt-1">
          {pendingActions(item.kind).map((action) => (
            <Button
              key={action}
              variant={action === 'dismiss' ? 'ghost' : 'outline'}
              disabled={disabled || busy}
              onClick={() => (action === 'fill' ? onFill() : onAction(item, action))}
            >
              {t(PENDING_ACTION_KEYS[action])}
            </Button>
          ))}
        </div>
      )}
    </li>
  )
}

export function SyncPendingDialog({ open, sync, disabled, onClose }: { open: boolean; sync: SyncStatusDto; disabled: boolean; onClose: () => void }) {
  const t = useT()
  const { data } = useSyncStore(pendingStore, sync, open)
  const [busyId, setBusyId] = useState<string | null>(null)
  const [fillingId, setFillingId] = useState<string | null>(null)
  const [errorField, setErrorField] = useState<string | null>(null)
  // 仅在已确认没有待处理（agent 的 `pendingCount` 为 0）且列表也为空时才收起：
  // 共享缓存里可能还留着别处取到的旧空列表，打开瞬间不能据此自行关闭。
  const empty = open && data !== null && data.length === 0 && (sync.pendingCount ?? 0) === 0

  // 全部处理完 = 没有待处理项可看，自动收起。
  useEffect(() => {
    if (empty) onClose()
  }, [empty, onClose])

  const act = async (item: SyncPendingDto, action: PendingAction, values?: CredentialValues) => {
    setBusyId(item.id)
    setErrorField(null)
    try {
      if (action === 'dismiss') await rpc.agent.sync.dismissPending({ id: item.id })
      else await rpc.agent.sync.acceptPending(acceptParams(item, action, values))
      setFillingId(null)
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
      setErrorField(fillErrorField(error))
    } finally {
      setBusyId(null)
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => !next && onClose()}
      title={t('syncPendingTitle')}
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
      ) : (
        <ul className="flex max-h-96 w-full flex-col gap-2 overflow-y-auto pb-2">
          {data.map((item) => (
            <PendingRow
              key={item.id}
              item={item}
              busy={busyId === item.id}
              disabled={disabled || busyId !== null}
              filling={fillingId === item.id}
              errorField={fillingId === item.id ? errorField : null}
              onAction={(target, action, values) => void act(target, action, values)}
              onFill={() => setFillingId(item.id)}
              onCancelFill={() => setFillingId(null)}
            />
          ))}
        </ul>
      )}
    </Dialog>
  )
}
