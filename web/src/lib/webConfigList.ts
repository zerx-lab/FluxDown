// `createConfigListPatcher` 的 Web 读写通道：全局快照 + 单例 `/rpc` 连接。

import type { ConfigListDeps } from './configList'
import { rpc, rpcStore } from './rpc'

export const webConfigListDeps: ConfigListDeps = {
  peekConfig: () => rpcStore.peek().snapshot?.daemon.config,
  getConfig: () => rpc.daemon.config.get(),
  patchConfig: (params) => rpc.daemon.config.patch(params),
  patchPreferences: (params) => rpc.agent.preferences.patch(params),
}
