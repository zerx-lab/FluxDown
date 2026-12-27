// RSS 页（GPUI `crates/rss`）：订阅源列（桌面 240px 可拖拽）| 条目区。
// 移动端（<=820px）为「订阅列表 → 条目详情」两级导航，详情里标题栏带返回键。
// 该页在 GPUI 里没有标题栏插槽，因此桌面标题栏保持空白。

import { ChevronLeft, Plus, Rss } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import type { ReactNode } from 'react'
import { useT } from '../../i18n'
import { useAgent, useConnection, useDaemon, useRpcSelector } from '../../lib/rpc'
import { CAPABILITY_AGENT_SUBSCRIPTION_TOOLS } from '../../lib/rpc/protocol'
import type { PluginDto, QueueDto, RssSourceDto } from '../../lib/rpc'
import { TitleBarSlot } from '../../shell'
import { useColumnWidth } from '../../lib/useColumnWidth'
import { Button, ColumnResizer, EmptyState, Icon, useIsMobile } from '../../ui'
import { sourceDisplayName } from './filter'
import { ItemPane } from './ItemPane'
import { SourceColumn } from './SourceColumn'
import { SourceEditor } from './SourceEditor'
import { useNowSeconds } from './useNow'
import { defaultSortDir, visibleSources } from './sourceView'
import { readRssViewPrefs, writeRssViewPrefs } from './viewPrefsStorage'
import type { SourceSortDir, SourceSortKey, SourceStatusFilter } from './sourceView'

const EMPTY_SOURCES: readonly RssSourceDto[] = []
const EMPTY_QUEUES: readonly QueueDto[] = []
const EMPTY_PLUGINS: readonly PluginDto[] = []
const COLUMN_STORAGE_KEY = 'fluxdown.web.rss.sourceColumnWidth'

export function RssPage() {
  const t = useT()
  const mobile = useIsMobile()
  const rawSources = useDaemon((daemon) => daemon.rssSources, EMPTY_SOURCES)
  const queues = useDaemon((daemon) => daemon.queues, EMPTY_QUEUES)
  const plugins = useDaemon((daemon) => daemon.plugins, EMPTY_PLUGINS)
  const daemonConnected = useAgent((snapshot) => snapshot.daemonConnected, false)
  const { phase } = useConnection()
  const stale = !daemonConnected || phase !== 'ready'
  const hello = useRpcSelector((state) => state.hello)
  const healthHost = !stale && hello?.capabilities?.includes(CAPABILITY_AGENT_SUBSCRIPTION_TOOLS) ? hello : null
  const now = useNowSeconds()
  const { width, handleProps } = useColumnWidth(COLUMN_STORAGE_KEY)

  const [initialPrefs] = useState(readRssViewPrefs)
  const sources = useMemo(() => [...rawSources].sort((a, b) => a.position - b.position), [rawSources])
  const [sourceQuery, setSourceQuery] = useState('')
  const [sourceSort, setSourceSort] = useState<SourceSortKey>(initialPrefs.sourceSort)
  const [sourceSortDir, setSourceSortDir] = useState<SourceSortDir>(initialPrefs.sourceSortDir)
  const [sourceFilter, setSourceFilter] = useState<SourceStatusFilter>('all')
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [detailOpen, setDetailOpen] = useState(false)
  const [query, setQuery] = useState('')
  const [oldestFirst, setOldestFirst] = useState(initialPrefs.itemsOldestFirst)
  const [refreshing, setRefreshing] = useState(false)
  const [editor, setEditor] = useState<{ key: number; source: RssSourceDto | null } | null>(null)

  useEffect(() => {
    writeRssViewPrefs({ sourceSort, sourceSortDir, itemsOldestFirst: oldestFirst })
  }, [sourceSort, sourceSortDir, oldestFirst])

  const displayedSources = useMemo(
    () => visibleSources(sources, sourceQuery, sourceFilter, sourceSort, sourceSortDir),
    [sources, sourceQuery, sourceFilter, sourceSort, sourceSortDir],
  )

  const handleSourceSortChange = useCallback(
    (nextSort: SourceSortKey) => {
      if (nextSort === sourceSort) {
        if (nextSort !== 'manual') {
          setSourceSortDir((dir) => (dir === 'asc' ? 'desc' : 'asc'))
        }
        return
      }
      setSourceSort(nextSort)
      setSourceSortDir(defaultSortDir(nextSort))
    },
    [sourceSort],
  )

  const handleClearSourceFilter = useCallback(() => {
    setSourceQuery('')
    setSourceFilter('all')
  }, [])
  const selected = sources.find((source) => source.sourceId === selectedId)
  // 所选订阅被删除 / 尚未选择：桌面回落到第一个；移动端回到列表。
  const active = selected ?? sources[0]
  const showDetail = mobile ? detailOpen && selected !== undefined : true

  // Do not retain grants, previews or pending credentials across sessions.
  useEffect(() => {
    if (stale) setEditor(null)
  }, [stale])

  const openEditor = (source: RssSourceDto | null) => setEditor((prev) => ({ key: (prev?.key ?? 0) + 1, source }))
  const select = (sourceId: string) => {
    setSelectedId(sourceId)
    setDetailOpen(true)
  }

  const column = (
    <SourceColumn
      sources={displayedSources}
      totalCount={sources.length}
      selectedId={active?.sourceId ?? null}
      refreshingId={refreshing && active ? active.sourceId : null}
      now={now}
      disabled={stale}
      query={sourceQuery}
      sort={sourceSort}
      sortDir={sourceSortDir}
      filter={sourceFilter}
      onQueryChange={setSourceQuery}
      onSortChange={handleSourceSortChange}
      onSortDirChange={setSourceSortDir}
      onFilterChange={setSourceFilter}
      onClearFilter={handleClearSourceFilter}
      onSelect={select}
      onAdd={() => openEditor(null)}
    />
  )
  const onRefreshingChange = useCallback((value: boolean) => setRefreshing(value), [])

  let pane: ReactNode
  if (active) {
    pane = (
      <ItemPane
        key={JSON.stringify([hello?.instanceId, active.sourceId, active.updatedAt])}
        source={active}
        healthHost={healthHost}
        stale={stale}
        now={now}
        mobile={mobile}
        query={query}
        onQueryChange={setQuery}
        oldestFirst={oldestFirst}
        onToggleSort={() => setOldestFirst((value) => !value)}
        onEdit={openEditor}
        onRefreshingChange={onRefreshingChange}
      />
    )
  } else {
    pane = (
      <EmptyState
        className="h-full"
        icon={Rss}
        title={t('rssAddSource')}
        description={t('rssSidebarEmptyHint')}
        action={
          <Button variant="primary" icon={Plus} disabled={stale} onClick={() => openEditor(null)}>
            {t('rssAddSource')}
          </Button>
        }
      />
    )
  }

  return (
    <div className="flex h-full min-h-0 w-full">
      {mobile && showDetail && selected ? (
        <TitleBarSlot>
          <Button variant="ghost" iconOnly aria-label={t('back')} onClick={() => setDetailOpen(false)}>
            <Icon icon={ChevronLeft} />
          </Button>
          <span className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">{sourceDisplayName(selected)}</span>
        </TitleBarSlot>
      ) : null}
      {mobile ? (
        <div className="h-full min-h-0 min-w-0 flex-1">{showDetail ? pane : column}</div>
      ) : (
        <>
          <aside className="h-full shrink-0 bg-chrome" style={{ width }}>
            {column}
          </aside>
          <ColumnResizer width={width} handleProps={handleProps} />
          <div className="h-full min-h-0 min-w-0 flex-1">{pane}</div>
        </>
      )}
      {editor && !stale ? (
        <SourceEditor
          key={editor.key}
          open
          source={editor.source}
          queues={queues}
          plugins={plugins}
          onSaved={(id) => {
            handleClearSourceFilter()
            setQuery('')
            select(id)
          }}
          onOpenChange={(open) => {
            if (!open) setEditor(null)
          }}
        />
      ) : null}
    </div>
  )
}
