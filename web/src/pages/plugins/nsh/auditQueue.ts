// 插件界面代码的特权动作审计（与 GPUI `crates/plugin_ui/src/audit.rs` 同阈值批量上报）。Web 与移动端共用，
// 上报通道由宿主给。

import type { PluginAuditRecordEntry } from '../../../lib/rpc/protocol'

const FLUSH_COUNT = 50
const FLUSH_INTERVAL_MS = 5_000

export interface PluginAudit {
  (identity: string, action: string, target: string, outcome: string): void
  /** 立即上报还没发的，等它结束；失败只记日志。 */
  flush(): Promise<void>
}

export function createPluginAudit(upload: (entries: PluginAuditRecordEntry[]) => Promise<unknown>): PluginAudit {
  let pending: PluginAuditRecordEntry[] = []
  let scheduled = false

  /** 满额时提前发走；之后到期的定时器遇到空缓冲直接返回。 */
  async function flush(): Promise<void> {
    const entries = pending
    pending = []
    if (entries.length === 0) return
    try {
      await upload(entries)
    } catch (error) {
      console.warn('plugin audit upload failed', error)
    }
  }

  const record = (identity: string, action: string, target: string, outcome: string): void => {
    // 界面调用插件自己的函数时，同一批里重复的只记一次：每秒查一次进度的界面不应把授权、安装等记录
    // 挤出上限。其他动作逐条记。
    const repeated = action === 'desktop.invoke' && pending.some((entry) =>
      entry.action === action && entry.identity === identity && entry.target === target && entry.outcome === outcome)
    if (repeated) return
    pending.push({ identity, action, target, outcome, detail: '' })
    if (pending.length >= FLUSH_COUNT) void flush()
    else if (!scheduled) {
      scheduled = true
      setTimeout(() => {
        scheduled = false
        void flush()
      }, FLUSH_INTERVAL_MS)
    }
  }
  return Object.assign(record, { flush })
}
