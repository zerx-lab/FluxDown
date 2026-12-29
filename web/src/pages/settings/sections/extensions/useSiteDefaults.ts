// 站点默认记录的读取：默认插件子页与首页冲突卡、入口卡共用。
// 成功读到（或 daemon 不支持插件）才算已加载；其余失败保持上一次列表。

import { useCallback, useEffect, useState } from 'react'
import { RpcError, rpc } from '../../../../lib/rpc'
import type { PluginDto, PluginSiteDefaultDto } from '../../../../lib/rpc'

export interface SiteDefaults {
  entries: readonly PluginSiteDefaultDto[]
  loaded: boolean
  refresh: () => Promise<void>
}

/** `page`：当前需要记录的页面（null = 不需要）。 */
export function useSiteDefaults(plugins: readonly PluginDto[], page: string | null): SiteDefaults {
  const [entries, setEntries] = useState<readonly PluginSiteDefaultDto[]>([])
  const [loaded, setLoaded] = useState(false)

  const refresh = useCallback(async () => {
    try {
      setEntries(await rpc.daemon.plugin.siteDefaults())
      setLoaded(true)
    } catch (error) {
      if (error instanceof RpcError && error.appCode === 'unsupported') {
        setEntries([])
        setLoaded(true)
      }
    }
  }, [])

  // 进入页面 / 插件列表变化时重新拉取。
  useEffect(() => {
    if (page !== null) void refresh()
  }, [refresh, plugins, page])

  return { entries, loaded, refresh }
}
