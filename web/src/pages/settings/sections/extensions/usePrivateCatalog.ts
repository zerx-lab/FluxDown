// 专属插件目录：`agent.privatePlugin.list` 拉取 FluxCloud 私有商店中为当前账号开通的条目。
// 目录只进内存：进入插件首页懒加载一次，不轮询；登录态变化时重拉；市场页「刷新」同时强制重拉。

import { useEffect, useRef, useState } from 'react'
import { rpc, useAgent } from '../../../../lib/rpc'
import { INITIAL_PRIVATE_CATALOG, MARKET_PAGE_SIZE, beginPrivateLoad, failedPrivateLoad } from './logic'
import type { PrivateCatalogState } from './logic'

export interface PrivateCatalog {
  state: PrivateCatalogState
  limit: number
  showMore: () => void
  query: string
  setQuery: (next: string) => void
  /** 丢弃已有目录重新加载。 */
  retry: () => Promise<void>
  /** 保留旧列表静默重拉。 */
  reload: () => Promise<void>
  /** 市场页「刷新」：已加载过才重拉；在途请求由 `generation` 作废，已有条目保持显示到新结果替换。 */
  refresh: () => void
}

export function usePrivateCatalog(active: boolean, stale: boolean): PrivateCatalog {
  const [catalog, setCatalog] = useState<PrivateCatalogState>(INITIAL_PRIVATE_CATALOG)
  const [limit, setLimit] = useState(MARKET_PAGE_SIZE)
  const [query, setQuery] = useState('')
  const requested = useRef(false)
  /** 只采纳最后一次请求的应答（登录态切换 / 重试会让更早的在途请求作废）。 */
  const generation = useRef(0)
  const signedIn = useAgent((snapshot) => snapshot.session !== null && snapshot.session !== undefined, false)

  /** `reset`：丢弃已有目录回到加载态（首次 / 重试 / 登录态变化）；否则保留旧列表静默刷新（刷新按钮 / 版本已变）。 */
  const load = async (reset: boolean) => {
    const mine = ++generation.current
    requested.current = true
    // 首次 / 重试 / 换账号从第一页开始；静默刷新（含安装后重拉）保持已展开的页数。
    if (reset) setLimit(MARKET_PAGE_SIZE)
    setCatalog((current) => beginPrivateLoad(current, reset))
    try {
      const result = await rpc.agent.privatePlugin.list()
      if (generation.current !== mine) return
      setCatalog({ loading: false, failed: false, signedIn: result.signedIn, entries: result.entries })
    } catch {
      if (generation.current !== mine) return
      setCatalog(failedPrivateLoad)
      setLimit(MARKET_PAGE_SIZE)
    }
  }
  const loadRef = useRef(load)
  loadRef.current = load

  useEffect(() => {
    if (!active || stale || requested.current) return
    void loadRef.current(true)
  }, [active, stale])

  const lastSignedIn = useRef(signedIn)
  useEffect(() => {
    if (lastSignedIn.current === signedIn) return
    lastSignedIn.current = signedIn
    if (requested.current) void loadRef.current(true)
  }, [signedIn])

  return {
    state: catalog,
    limit,
    showMore: () => setLimit((current) => current + MARKET_PAGE_SIZE),
    query,
    setQuery: (next: string) => {
      setQuery(next)
      setLimit(MARKET_PAGE_SIZE)
    },
    retry: () => load(true),
    reload: () => load(false),
    refresh: () => {
      if (!stale && requested.current) void load(false)
    },
  }
}
