// `daemon.plugin.ui.package` 结果按 `identity + view + revision` 缓存；同一视图只留最新修订。

import { rpc } from '../../../lib/rpc'
import type { PluginUiPackageDto } from '../../../lib/rpc'

const cache = new Map<string, { revision: number; package: Promise<PluginUiPackageDto> }>()

/** `revision` 是 `PluginDto.packageRevision`；旧 daemon 不下发时每次重取。 */
export function loadPluginPackage(identity: string, view: string, revision: number | undefined): Promise<PluginUiPackageDto> {
  if (revision === undefined) return rpc.daemon.plugin.uiPackage({ identity, view })
  const key = `${identity}\n${view}`
  const cached = cache.get(key)
  if (cached?.revision === revision) return cached.package
  const entry = { revision, package: rpc.daemon.plugin.uiPackage({ identity, view }) }
  cache.set(key, entry)
  entry.package.catch(() => {
    if (cache.get(key) === entry) cache.delete(key)
  })
  return entry.package
}
