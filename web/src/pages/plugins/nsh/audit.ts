// 插件界面代码的特权动作审计（与 GPUI `crates/plugin_ui/src/audit.rs` 同阈值批量上报）。

import { rpc } from '../../../lib/rpc'
import type { PluginAuditRecordEntry } from '../../../lib/rpc'

const FLUSH_COUNT = 50
const FLUSH_INTERVAL_MS = 5_000

let pending: PluginAuditRecordEntry[] = []
let scheduled = false

/** 满额时提前发走；之后到期的定时器遇到空缓冲直接返回。 */
function flush(): void {
  const entries = pending
  pending = []
  if (entries.length === 0) return
  void rpc.daemon.plugin.auditRecord({ entries }).catch((error: unknown) => {
    console.warn('plugin audit upload failed', error)
  })
}

export function recordPluginAudit(identity: string, action: string, target: string, outcome: string): void {
  pending.push({ identity, action, target, outcome, detail: '' })
  if (pending.length >= FLUSH_COUNT) flush()
  else if (!scheduled) {
    scheduled = true
    setTimeout(() => {
      scheduled = false
      flush()
    }, FLUSH_INTERVAL_MS)
  }
}
