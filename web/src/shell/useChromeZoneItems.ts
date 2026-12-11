import { useDaemon } from '../lib/rpc'
import { useVersionBadge } from '../lib/update'
import { ACTIVITY_ENTRIES } from './activity'
import type { ChromeZone } from './chromeLayout'
import { useChromeEdit, useChromeLayout } from './chromeStore'
import { useActivityEntryVisible, useAssistantVisible } from './useVisibleActivityEntries'

const selectDiskKnown = (daemon: { runtimeStats: { diskFreeBytes: number | null } }) => daemon.runtimeStats.diskFreeBytes != null

/**
 * 某区域里当前应显示的条目 id（布局顺序）：
 * - 有 `ui.show_activity_*` 偏好的内置入口由偏好决定显隐（编辑态照常保留以便切换，除非云端能力关闭）；
 * - 其余条目由本地布局 `hidden` 决定（编辑态保留，用于切换回来）；
 * - 剩余空间 daemon 未上报时不占位（编辑态保留，便于拖动）；
 * - 版本条目被隐藏时，有更新状态（新版本 / 下载中 / 待重启 / 失败）仍临时显示，更新提示不随之丢失。
 */
export function useChromeZoneItems(zone: ChromeZone): readonly string[] {
  const layout = useChromeLayout()
  const { editing } = useChromeEdit()
  const entryVisible = useActivityEntryVisible()
  const assistantCloud = useAssistantVisible()
  const diskKnown = useDaemon(selectDiskKnown, false)
  const updateAttention = useVersionBadge() !== null
  return layout[zone].filter((id) => {
    const entry = ACTIVITY_ENTRIES.find((item) => item.id === id)
    if (entry?.prefKey !== undefined) {
      if (id === 'assistantPanel' && !assistantCloud) return false
      return editing || entryVisible(entry)
    }
    if (!editing && layout.hidden.includes(id) && !(id === 'appVersion' && updateAttention)) return false
    return id !== 'diskFree' || diskKnown || editing
  })
}
