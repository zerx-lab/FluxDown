// 公开市场目录与收藏：`daemon.plugin.marketList` 拉取索引，前端关键字过滤 + 排序 + 分页展开。
// 首页（可更新 / 已撤回提示）与市场子页共用，状态放在插件页根组件。

import { useEffect, useMemo, useRef, useState } from 'react'
import { useT } from '../../../../i18n'
import { RpcError, rpc, useAgent } from '../../../../lib/rpc'
import type { MarketEntryDto } from '../../../../lib/rpc'
import { extensionErrorText } from './errors'
import { MARKET_PAGE_SIZE, arrangeMarket, filterMarket, latestPerPlugin, marketNeedsLoad, pageOf } from './logic'
import type { MarketLoadState, MarketSort } from './logic'

interface MarketState {
  loading: boolean
  error: string | null
  entries: MarketEntryDto[]
}

/** 收藏星标的全部状态。 */
export interface FavoriteControl {
  title: string
  pressed: boolean
  disabled: boolean
  loading: boolean
  count: number
  onToggle: () => void
}

export interface MarketCatalog {
  loading: boolean
  error: string | null
  /** 全部版本条目（含撤回历史）。 */
  entries: readonly MarketEntryDto[]
  /** 每插件一条可装版本。 */
  catalog: readonly MarketEntryDto[]
  load: () => Promise<void>
  query: string
  setQuery: (next: string) => void
  sort: MarketSort
  setSort: (next: MarketSort) => void
  signedIn: boolean
  favoritesUsable: boolean
  favoritesFailed: boolean
  favoritesOnly: boolean
  toggleFavoritesOnly: () => void
  favorite: (pluginId: string) => FavoriteControl
  filtered: readonly MarketEntryDto[]
  page: { visible: MarketEntryDto[]; remaining: number }
  showMore: () => void
}

/** `page`：当前需要目录的页面（null = 不需要）；每次进入时检查目录是否过期。 */
export function useMarketCatalog(page: string | null, stale: boolean, onError: (error: unknown) => void): MarketCatalog {
  const t = useT()
  const [market, setMarket] = useState<MarketState>({ loading: false, error: null, entries: [] })
  const [query, setQuery] = useState('')
  const [limit, setLimit] = useState(MARKET_PAGE_SIZE)
  const loadState = useRef<MarketLoadState>({ requested: false, retryOnReconnect: false, failed: false, loadedAt: null })
  const inflight = useRef<Promise<void> | null>(null)
  const signedIn = useAgent((snapshot) => snapshot.session !== null && snapshot.session !== undefined, false)
  const [sort, setSort] = useState<MarketSort>('default')
  const [favoritesOnlyRaw, setFavoritesOnly] = useState(false)
  const [counts, setCounts] = useState<Record<string, number>>({})
  const [mine, setMine] = useState<string[]>([])
  const [favoritesFailed, setFavoritesFailed] = useState(false)
  const [favPending, setFavPending] = useState<ReadonlySet<string>>(new Set())
  const loadFavorites = async () => {
    try {
      const result = await rpc.agent.pluginFavorite.list()
      setCounts(result.counts)
      setMine(result.mine)
      setFavoritesFailed(false)
    } catch {
      // 收藏失败不影响市场列表：计数清空、星标禁用并给出内联提示。
      setCounts({})
      setMine([])
      setFavoritesFailed(true)
    }
  }

  const fetchCatalog = async () => {
    loadState.current = { ...loadState.current, requested: true, retryOnReconnect: false, failed: false }
    setMarket((current) => ({ ...current, loading: true, error: null }))
    void loadFavorites()
    try {
      const entries = await rpc.daemon.plugin.marketList()
      loadState.current = { ...loadState.current, failed: false, loadedAt: Date.now() }
      setMarket({ loading: false, error: null, entries })
    } catch (error) {
      // 断连 / 超时类失败：连接恢复后自动重试一次；其他失败保持手动刷新。
      const transport = error instanceof RpcError && (error.appCode === 'unavailable' || error.appCode === 'timeout')
      loadState.current = { ...loadState.current, failed: true, retryOnReconnect: transport }
      setMarket((current) => ({ ...current, loading: false, error: extensionErrorText(t, error) }))
    }
  }
  /** 同一时刻只有一个目录请求：在途时复用其 Promise。 */
  const load = (): Promise<void> => {
    inflight.current ??= fetchCatalog().finally(() => {
      inflight.current = null
    })
    return inflight.current
  }
  const loadRef = useRef(load)
  loadRef.current = load
  const loadFavoritesRef = useRef(loadFavorites)
  loadFavoritesRef.current = loadFavorites

  // 登录态变化（登录 / 登出）且市场已请求过时重新拉收藏。
  const lastSignedIn = useRef(signedIn)
  useEffect(() => {
    if (lastSignedIn.current === signedIn) return
    lastSignedIn.current = signedIn
    if (loadState.current.requested) void loadFavoritesRef.current()
  }, [signedIn])

  // 进入首页 / 市场页且连接就绪时按需拉取：从未请求、断连失败待重试、或目录已超过
  // `MARKET_MAX_AGE_MS`（与 GPUI `ensure_market_loaded` 一致）；在途请求不重复发起。
  useEffect(() => {
    if (page === null || stale || inflight.current !== null) return
    if (marketNeedsLoad(loadState.current, Date.now())) void loadRef.current()
  }, [page, stale])

  const mineSet = useMemo(() => new Set(mine), [mine])
  const favoritesUsable = signedIn && !favoritesFailed
  const favoritesOnly = favoritesOnlyRaw && favoritesUsable
  const catalog = useMemo(() => latestPerPlugin(market.entries), [market.entries])
  const filtered = useMemo(
    () => arrangeMarket(filterMarket(catalog, query), sort, counts, mineSet, favoritesOnly),
    [catalog, query, sort, counts, mineSet, favoritesOnly],
  )

  const toggleFavorite = async (pluginId: string) => {
    if (favPending.has(pluginId)) return
    const target = !mineSet.has(pluginId)
    setFavPending((current) => new Set(current).add(pluginId))
    try {
      const result = await rpc.agent.pluginFavorite.set({ pluginId, favorited: target })
      setMine((current) => {
        const rest = current.filter((id) => id !== pluginId)
        return result.favorited ? [pluginId, ...rest] : rest
      })
      setCounts((current) => ({ ...current, [pluginId]: result.count }))
    } catch (error) {
      onError(error)
    } finally {
      setFavPending((current) => {
        const next = new Set(current)
        next.delete(pluginId)
        return next
      })
    }
  }

  const favorite = (pluginId: string): FavoriteControl => ({
    title: t(!signedIn ? 'marketFavoriteLoginRequired' : mineSet.has(pluginId) ? 'marketFavoriteRemove' : 'marketFavoriteAdd'),
    pressed: mineSet.has(pluginId),
    disabled: !favoritesUsable,
    loading: favPending.has(pluginId),
    count: counts[pluginId] ?? 0,
    onToggle: () => void toggleFavorite(pluginId),
  })

  return {
    loading: market.loading,
    error: market.error,
    entries: market.entries,
    catalog,
    load,
    query,
    setQuery: (next: string) => {
      setQuery(next)
      setLimit(MARKET_PAGE_SIZE)
    },
    sort,
    setSort: (next: MarketSort) => {
      setSort(next)
      setLimit(MARKET_PAGE_SIZE)
    },
    signedIn,
    favoritesUsable,
    favoritesFailed,
    favoritesOnly,
    toggleFavoritesOnly: () => {
      setFavoritesOnly((current) => !current)
      setLimit(MARKET_PAGE_SIZE)
    },
    favorite,
    filtered,
    page: pageOf(filtered, limit),
    showMore: () => setLimit((current) => current + MARKET_PAGE_SIZE),
  }
}
