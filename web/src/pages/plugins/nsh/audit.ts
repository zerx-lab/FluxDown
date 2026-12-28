// Web 端的插件审计队列：经当前连接的 daemon 上报。

import { rpc } from '../../../lib/rpc'
import { createPluginAudit } from './auditQueue'

export const recordPluginAudit = createPluginAudit((entries) => rpc.daemon.plugin.auditRecord({ entries }))
