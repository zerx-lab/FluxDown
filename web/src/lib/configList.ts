// daemon 配置键里「JSON 数组字符串」的读-改-写（webhook 端点、站点代理规则等共用）。
// 纯工厂：读写通道由宿主注入（Web 见 webConfigList.ts）。

import { RpcError } from './rpc/error'
import type { DaemonConfigPatch, DaemonConfigSnapshot, PreferencesPatchParams } from './rpc/protocol'

/** 与 GPUI `MAX_CONFLICT_RETRIES` 一致：修订冲突时的自动重试上限。 */
const MAX_CONFLICT_RETRIES = 3

/** 配置读写通道。 */
export interface ConfigListDeps {
  /** 本地快照里的当前配置；快照未就绪时返回 undefined（改为 `getConfig`）。 */
  peekConfig: () => DaemonConfigSnapshot | undefined
  /** `daemon.config.get` */
  getConfig: () => Promise<DaemonConfigSnapshot>
  /** `daemon.config.patch` */
  patchConfig: (params: DaemonConfigPatch) => Promise<unknown>
  /** `agent.preferences.patch` */
  patchPreferences: (params: PreferencesPatchParams) => Promise<unknown>
}

/** 列表写入器：`mutate` 返回 `null` 表示无需写入。 */
export type ConfigListPatcher<T> = (mutate: (list: T[]) => T[] | null) => Promise<void>

/**
 * 创建某个配置键的列表写入器。`mutate` 返回 `null` 表示无需写入。
 * 每次都基于最新快照重新计算，`expectedRevision` 冲突时重新 `config.get` 后再算一遍
 * （最多 3 次），避免覆盖别处（另一浏览器 / GPUI 客户端）的并发修改。
 * 写入串行化：连续操作不会互相制造冲突；同一配置键在一个宿主里只应创建一个写入器。
 *
 * `syncKey`：该配置键属于云同步目录时的同步键名；此时必须经 `agent.preferences.patch` 写入
 * （值为 JSON 字符串），不得走 `daemon.config.patch`。该路径没有修订号保护，所以每次计算前都
 * 重新 `daemon.config.get`，避免基于过期快照覆盖前一次（或别处）刚写入的列表。
 */
export function createConfigListPatcher<T>(
  deps: ConfigListDeps,
  key: string,
  parse: (raw: string | undefined) => T[],
  encode: (list: T[]) => string,
  syncKey?: string,
): ConfigListPatcher<T> {
  let writeChain: Promise<unknown> = Promise.resolve()
  return (mutate) => {
    const run = async (): Promise<void> => {
      let config = syncKey !== undefined ? undefined : deps.peekConfig()
      for (let attempt = 0; ; attempt += 1) {
        if (!config) config = await deps.getConfig()
        const next = mutate(parse(config.values[key]))
        if (next === null) return
        try {
          if (syncKey !== undefined) {
            await deps.patchPreferences({ values: { [syncKey]: encode(next) } })
            return
          }
          await deps.patchConfig({
            expectedRevision: config.revision,
            values: { [key]: encode(next) },
          })
          return
        } catch (error) {
          if (error instanceof RpcError && error.is('conflict') && attempt < MAX_CONFLICT_RETRIES) {
            config = await deps.getConfig()
            continue
          }
          throw error
        }
      }
    }
    const result = writeChain.then(run, run)
    writeChain = result.catch(() => undefined)
    return result
  }
}
