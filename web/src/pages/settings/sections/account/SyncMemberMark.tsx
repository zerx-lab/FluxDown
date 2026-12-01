// RSS 页 / Webhook 设置页里的云同步呈现（设计 §6）：
// - `SyncedBadge`：成员（订阅 / 端点）正在云同步时的「已同步」徽标，悬浮提示最近一次改动来自哪台设备；
// - `SyncDraftRows`：其他设备同步来、但缺凭据而没建出来的成员，以占位行列出，点「补填」打开补填对话框。
// 数据全部来自 `agent.sync.scope` / `agent.sync.pending`，未登录或未开启同步时什么也不显示。

import { useState } from 'react'
import { useT } from '../../../../i18n'
import type { SyncPendingDto } from '../../../../lib/rpc'
import { useSyncPending, useSyncScope, useSyncAccess } from '../../../../lib/syncData'
import { Badge, Button, Tooltip } from '../../../../ui'
import { SyncFillDialog } from './SyncFillDialog'
import { credentialDrafts, syncedMember } from './syncScope'

/** 成员 `id` 在 `scopeKey` 集合里正在云同步时的徽标；否则不渲染。 */
export function SyncedBadge({ scopeKey, id }: { scopeKey: string; id: string }) {
  const t = useT()
  const { data } = useSyncScope()
  const member = syncedMember(data, scopeKey, id)
  if (member === null) return null
  const badge = <Badge tone="accent">{t('syncBadgeSynced')}</Badge>
  return member.lastDevice ? <Tooltip content={t('syncPendingFrom', { device: member.lastDevice })}>{badge}</Tooltip> : badge
}

function DraftRow({ item, disabled, onFill }: { item: SyncPendingDto; disabled: boolean; onFill: () => void }) {
  const t = useT()
  return (
    <div className="flex w-full min-w-0 items-center gap-2 rounded-md border border-dashed border-hairline px-2 py-1.5 coarse:py-2">
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <div className="truncate text-sm text-muted-foreground">{item.label}</div>
        <div className="truncate text-xs text-text-tertiary">{t('syncDraftRowHint')}</div>
      </div>
      <Button variant="outline" className="shrink-0" disabled={disabled} onClick={onFill}>
        {t('syncPendingFill')}
      </Button>
    </div>
  )
}

/** `scopeKey` 集合下等待补填凭据的草稿占位行。 */
export function SyncDraftRows({ scopeKey }: { scopeKey: string }) {
  const { readOnly } = useSyncAccess()
  const { data } = useSyncPending()
  const [fillingId, setFillingId] = useState<string | null>(null)
  const drafts = credentialDrafts(data, scopeKey)
  if (drafts.length === 0) return null
  const filling = drafts.find((item) => item.id === fillingId) ?? null
  return (
    <>
      {drafts.map((item) => (
        <DraftRow key={item.id} item={item} disabled={readOnly} onFill={() => setFillingId(item.id)} />
      ))}
      <SyncFillDialog item={filling} disabled={readOnly} onClose={() => setFillingId(null)} />
    </>
  )
}
