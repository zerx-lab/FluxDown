// 订阅源列（GPUI `RssView::render_source` + 侧栏头）：桌面 240px 可拖拽；移动端为整屏列表。

import { ArrowUpDown, ChevronRight, Plus, Rss, Search, X } from 'lucide-react'
import { useMemo } from 'react'
import { useT } from '../../i18n'
import { cn } from '../../lib/cn'
import type { RssSourceDto } from '../../lib/rpc'
import { ActionMenu, Button, Icon, Input, Tooltip } from '../../ui'
import type { MenuEntry } from '../../ui'
import { SourceSyncBadge, SourceSyncDrafts } from '../../shell/RssIntegrations'
import { sourceDisplayName } from './filter'
import { sourceStatusLine } from './format'
import { TransferMenu } from './TransferMenu'
import {
  SOURCE_FILTER_OPTIONS,
  SOURCE_SORT_OPTIONS,
  sourceFilterLabelKey,
  sourceSortLabelKey,
  supportsSortDir,
} from './sourceView'
import type { SourceSortDir, SourceSortKey, SourceStatusFilter } from './sourceView'
function SourceRow({
  source,
  selected,
  refreshing,
  now,
  sourceSort,
  onSelect,
}: {
  source: RssSourceDto
  selected: boolean
  refreshing: boolean
  now: number
  sourceSort: SourceSortKey
  onSelect: () => void
}) {
  const t = useT()
  const unhealthy = source.lastError !== ''
  return (
    <button
      type="button"
      aria-current={selected ? 'true' : undefined}
      onClick={onSelect}
      className={cn(
        'flex w-full min-w-0 items-center gap-2 rounded-[var(--fx-components-nav-item-radius)] px-2 py-1.5 text-left transition-colors',
        'mobile:min-h-touch mobile:gap-3 mobile:px-3',
        selected ? 'bg-nav-selected' : 'hover:bg-nav-hover',
      )}
    >
      <Icon icon={Rss} className={cn(unhealthy ? 'text-destructive' : selected ? 'text-nav-selected-icon' : 'text-muted-foreground')} />
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="flex min-w-0 items-center gap-1.5">
          <span className={cn('truncate text-sm', selected ? 'font-medium text-nav-selected-foreground' : 'text-muted-foreground mobile:text-foreground')}>
            {sourceDisplayName(source)}
          </span>
          <SourceSyncBadge sourceId={source.sourceId} />
        </span>
        <span className={cn('truncate text-xs tabular', unhealthy ? 'text-destructive' : 'text-text-tertiary')}>
          {sourceStatusLine(t, source, refreshing, now, sourceSort)}
        </span>
      </span>
      {source.unreadCount > 0 ? (
        <Tooltip content={t('rssUnreadCount', { n: source.unreadCount })}>
          <span className="shrink-0 rounded-full bg-muted px-1.5 text-caption font-medium text-muted-foreground tabular">{source.unreadCount}</span>
        </Tooltip>
      ) : null}
      <Icon icon={ChevronRight} className="text-text-tertiary desktop:hidden" />
    </button>
  )
}

export function SourceColumn({
  sources,
  totalCount,
  selectedId,
  refreshingId,
  now,
  disabled,
  query,
  sort,
  sortDir,
  filter,
  onQueryChange,
  onSortChange,
  onSortDirChange,
  onFilterChange,
  onClearFilter,
  onSelect,
  onAdd,
}: {
  sources: readonly RssSourceDto[]
  totalCount: number
  selectedId: string | null
  refreshingId: string | null
  now: number
  disabled: boolean
  query: string
  sort: SourceSortKey
  sortDir: SourceSortDir
  filter: SourceStatusFilter
  onQueryChange: (value: string) => void
  onSortChange: (sort: SourceSortKey) => void
  onSortDirChange: (dir: SourceSortDir) => void
  onFilterChange: (filter: SourceStatusFilter) => void
  onClearFilter: () => void
  onSelect: (sourceId: string) => void
  onAdd: () => void
}) {
  const t = useT()
  const filterActive = query.trim() !== '' || filter !== 'all'
  const menuActive = sort !== 'manual' || filter !== 'all'
  const countLabel = filterActive ? `${sources.length}/${totalCount}` : String(totalCount)

  const menuEntries = useMemo<MenuEntry[]>(() => {
    const entries: MenuEntry[] = [
      { type: 'label', key: 'sort-section', label: t('rssSourceSortSection') },
      ...SOURCE_SORT_OPTIONS.map((option): MenuEntry => ({
        type: 'item',
        key: `sort-${option.key}`,
        label: t(option.labelKey),
        checked: sort === option.key,
        onSelect: () => onSortChange(option.key),
      })),
    ]
    if (supportsSortDir(sort)) {
      entries.push(
        { type: 'separator', key: 'dir-sep' },
        {
          type: 'item',
          key: 'dir-asc',
          label: t('viewSortAscending'),
          checked: sortDir === 'asc',
          onSelect: () => onSortDirChange('asc'),
        },
        {
          type: 'item',
          key: 'dir-desc',
          label: t('viewSortDescending'),
          checked: sortDir === 'desc',
          onSelect: () => onSortDirChange('desc'),
        },
      )
    }
    entries.push(
      { type: 'separator', key: 'filter-sep' },
      { type: 'label', key: 'filter-section', label: t('rssSourceFilterSection') },
      ...SOURCE_FILTER_OPTIONS.map((option): MenuEntry => ({
        type: 'item',
        key: `filter-${option.key}`,
        label: t(option.labelKey),
        checked: filter === option.key,
        onSelect: () => onFilterChange(option.key),
      })),
    )
    return entries
  }, [t, sort, sortDir, filter, onSortChange, onSortDirChange, onFilterChange])

  return (
    <div className="flex h-full min-h-0 flex-col bg-chrome">
      <div className="flex shrink-0 items-center gap-1 pt-3 pr-2 pb-2 pl-4">
        <span className="min-w-0 truncate text-caption font-medium text-text-tertiary" title={t('rssSubscriptions')}>{t('rssSubscriptions')}</span>
        <span className="rounded-full bg-muted px-1.5 text-caption font-medium text-muted-foreground tabular">{countLabel}</span>
        <span className="flex-1" />
        {totalCount > 0 ? (
          <ActionMenu
            title={t('rssSourceSortAndFilter')}
            entries={menuEntries}
            trigger={
              <Button
                variant="ghost"
                iconOnly
                aria-label={t('rssSourceSortAndFilter')}
                title={t('rssSourceSortAndFilter')}
                className={cn(menuActive ? 'text-primary' : 'text-muted-foreground hover:text-foreground')}
              >
                <Icon icon={ArrowUpDown} size="md" />
              </Button>
            }
          />
        ) : null}
        {!disabled ? <TransferMenu empty={totalCount === 0} onImported={onClearFilter} /> : null}
        <Tooltip content={t('rssAddSource')}>
          <Button variant="ghost" iconOnly aria-label={t('rssAddSource')} className="text-muted-foreground hover:text-foreground" disabled={disabled} onClick={onAdd}>
            <Icon icon={Plus} size="md" />
          </Button>
        </Tooltip>
      </div>
      {totalCount > 0 ? (
        <div className="shrink-0 px-2 pb-1.5">
          <div className="relative">
            <Icon icon={Search} size="sm" className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-text-tertiary" />
            <Input
              value={query}
              onChange={(event) => onQueryChange(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Escape' && query !== '') {
                  event.preventDefault()
                  onQueryChange('')
                }
              }}
              placeholder={t('rssSourceSearchHint')}
              aria-label={t('rssSourceSearchHint')}
              className="pl-7 text-xs"
              trailing={
                query !== '' ? (
                  <Button
                    variant="ghost"
                    iconOnly
                    aria-label={t('rssSourceClearFilter')}
                    className="text-text-tertiary hover:text-foreground"
                    onClick={() => onQueryChange('')}
                  >
                    <Icon icon={X} size="sm" />
                  </Button>
                ) : undefined
              }
            />
          </div>
          {menuActive ? (
            <div className="mt-1.5 flex items-center gap-1.5 px-1">
              {filter !== 'all' ? (
                <button
                  type="button"
                  onClick={() => onFilterChange('all')}
                  className="inline-flex items-center gap-1 rounded-full border border-hairline bg-surface px-2 py-0.5 text-caption text-foreground hover:bg-nav-hover"
                >
                  <span>{t(sourceFilterLabelKey(filter))}</span>
                  <Icon icon={X} size="sm" className="text-text-tertiary" />
                </button>
              ) : null}
              <span className="flex-1" />
              {sort !== 'manual' ? (
                <button
                  type="button"
                  title={t(sortDir === 'asc' ? 'viewSortDescending' : 'viewSortAscending')}
                  onClick={() => onSortDirChange(sortDir === 'asc' ? 'desc' : 'asc')}
                  className="truncate rounded px-1.5 py-0.5 text-caption text-text-tertiary transition-colors hover:bg-nav-hover hover:text-foreground"
                >
                  {t(sourceSortLabelKey(sort))} {sortDir === 'asc' ? '↑' : '↓'}
                </button>
              ) : null}
            </div>
          ) : null}
        </div>
      ) : null}
      <div className="flex min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto px-2 pb-2">
        {totalCount === 0 ? <p className="px-2 py-4 text-xs text-text-tertiary">{t('rssSidebarEmptyHint')}</p> : null}
        {totalCount > 0 && sources.length === 0 ? (
          <div className="flex flex-col items-start gap-2 px-2 py-4">
            <p className="text-xs text-text-tertiary">{t('rssSourceNoMatch')}</p>
            <Button variant="outline" onClick={onClearFilter}>
              {t('rssSourceClearFilter')}
            </Button>
          </div>
        ) : null}
        {sources.map((source) => (
          <SourceRow
            key={source.sourceId}
            source={source}
            selected={source.sourceId === selectedId}
            refreshing={source.sourceId === refreshingId}
            now={now}
            sourceSort={sort}
            onSelect={() => onSelect(source.sourceId)}
          />
        ))}
        {!filterActive ? <SourceSyncDrafts /> : null}
      </div>
    </div>
  )
}
