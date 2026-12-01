// 设置行标题旁的云标记（设计 §6）：绑定了同步目录键、且已登录并开启配置同步的行显示云图标——
// 同步中为实心云，本设备专属为划线云；点击切换该键，与同步页同源（`agent.sync.setLocalOnly`，
// 恢复同步时先问以哪一侧为准）。键不在范围树里（目录外 / 此设备不支持）的行不显示。

import { Cloud, CloudOff } from 'lucide-react'
import { useT } from '../../../i18n'
import { cn } from '../../../lib/cn'
import { useSyncAccess, useSyncScope } from '../../../lib/syncData'
import type { SyncScopeItemDto } from '../../../lib/rpc'
import { Icon, Tooltip } from '../../../ui'
import { useSyncToggle } from '../sections/account/SyncPreferDialog'
import { itemText, rowSyncItem } from '../sections/account/syncScope'

function RowSyncToggle({ item, readOnly }: { item: SyncScopeItemDto; readOnly: boolean }) {
  const t = useT()
  const { toggle, dialog } = useSyncToggle()
  const label = t(item.synced ? 'syncRowToggleOn' : 'syncRowToggleOff')
  return (
    <>
      <Tooltip content={label}>
        <button
          type="button"
          aria-label={label}
          aria-pressed={item.synced}
          disabled={readOnly}
          onClick={() => toggle({ keys: [item.key], localOnly: item.synced, names: [itemText(item.key, item.kind, item.label, t)] })}
          className={cn(
            'inline-flex shrink-0 items-center justify-center rounded-sm hover:text-foreground disabled:cursor-not-allowed disabled:opacity-50 coarse:size-8',
            item.synced ? 'text-primary' : 'text-text-tertiary',
          )}
        >
          <Icon icon={item.synced ? Cloud : CloudOff} />
        </button>
      </Tooltip>
      {dialog}
    </>
  )
}

export function SyncRowMark({ syncKey }: { syncKey: string }) {
  const { active, readOnly } = useSyncAccess()
  const scope = useSyncScope()
  const item = active ? rowSyncItem(scope.data, syncKey) : null
  return item === null ? null : <RowSyncToggle item={item} readOnly={readOnly} />
}
