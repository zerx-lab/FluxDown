import { expect, test } from 'bun:test'

import type { PluginAuditRecordEntry } from '../../../lib/rpc/protocol'
import { createPluginAudit } from './auditQueue'

test('同一批里重复的界面轮询只记一次,其他动作逐条记', async () => {
  const batches: PluginAuditRecordEntry[][] = []
  const audit = createPluginAudit(async (entries) => { batches.push(entries) })
  for (let i = 0; i < 3; i += 1) {
    audit('a@b', 'desktop.invoke', 'progress', 'ok')
    audit('a@b', 'desktop.call', 'daemon.task.delete', 'ok')
  }
  audit('c@d', 'desktop.invoke', 'progress', 'ok')
  await audit.flush()
  audit('a@b', 'desktop.invoke', 'progress', 'ok')
  await audit.flush()
  expect(batches.map((batch) => batch.length)).toEqual([5, 1])
})
