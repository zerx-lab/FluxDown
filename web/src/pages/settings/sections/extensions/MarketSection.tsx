// 「插件市场」子页（对应 GPUI `pages/market_page.rs`）：搜索 / 排序 / 收藏工具栏 + 双列卡片（窄宽度单列）。

import { Info, Package, RotateCw, Search, Star } from 'lucide-react'
import { useMemo } from 'react'
import { useI18n } from '../../../../i18n'
import { cn } from '../../../../lib/cn'
import type { MarketEntryDto, PluginDto } from '../../../../lib/rpc'
import { Badge, Button, Card, EmptyState, Icon, Select, Spinner, Tooltip } from '../../../../ui'
import { ExtLink, IconButton, InstallFailure, MarketActionButton, MarketSearchInput, RiskBadge, StatusLine, Tile } from './common'
import { pluginGlyph } from './glyph'
import { installedVersionYanked, localizedMarketEntry, marketAction, riskOf, yankedLabelKey } from './logic'
import type { MarketSort } from './logic'
import { useHostVersion } from './useHostVersion'
import type { FavoriteControl, MarketCatalog } from './useMarketCatalog'
import type { MarketInstall } from './useMarketInstall'

function FavoriteButton({ favorite }: { favorite: FavoriteControl }) {
  return (
    <Tooltip content={favorite.title}>
      <Button
        variant="ghost"
        aria-label={favorite.title}
        aria-pressed={favorite.pressed}
        disabled={favorite.disabled || favorite.loading}
        loading={favorite.loading}
        onClick={favorite.onToggle}
        className={cn('gap-1 px-2 tabular', favorite.pressed ? 'text-accent-text' : 'text-muted-foreground hover:text-foreground')}
      >
        {favorite.loading ? null : <Icon icon={Star} size="md" className={favorite.pressed ? 'fill-current' : undefined} />}
        {favorite.count > 0 ? <span className="text-xs">{favorite.count}</span> : null}
      </Button>
    </Tooltip>
  )
}

export function MarketSection({
  market,
  installs,
  plugins,
  stale,
  installError,
  onDismissError,
  onRefresh,
  onShowDetail,
}: {
  market: MarketCatalog
  installs: MarketInstall
  plugins: readonly PluginDto[]
  stale: boolean
  installError: string | undefined
  onDismissError: () => void
  /** 「刷新」= 公开市场 + 专属目录一起重拉。 */
  onRefresh: () => void
  onShowDetail: (entry: MarketEntryDto) => void
}) {
  const { t, locale } = useI18n()
  const hostVersion = useHostVersion()
  const installedById = useMemo(() => new Map(plugins.map((plugin) => [plugin.identity, plugin])), [plugins])
  const emptyFavorites = market.favoritesOnly && market.query.trim() === ''

  let body
  if (market.loading && market.entries.length === 0) {
    body = (
      <div className="flex items-center gap-2 text-xs text-muted-foreground">
        <Spinner size="md" />
        {t('pluginCommonLoading')}
      </div>
    )
  } else if (market.error) {
    body = <StatusLine>{t('marketLoadFailed', { message: market.error })}</StatusLine>
  } else if (market.catalog.length === 0) {
    body = <EmptyState icon={Package} title={t('marketEmpty')} />
  } else if (market.filtered.length === 0) {
    body = <EmptyState icon={emptyFavorites ? Star : Search} title={t(emptyFavorites ? 'marketFavoritesEmpty' : 'marketSearchNoResult')} />
  } else {
    body = (
      <>
        <div className="grid w-full grid-cols-[repeat(auto-fill,minmax(min(260px,100%),1fr))] gap-3">
          {market.page.visible.map((entry) => {
            const installed = installedById.get(entry.pluginId)
            const installedYanked = installed ? installedVersionYanked(market.entries, installed) : null
            const installedYankedKey = installedYanked ? yankedLabelKey(installedYanked) : null
            const yankedKey = yankedLabelKey(entry.yanked)
            const display = localizedMarketEntry(entry, locale)
            const name = display.name || entry.pluginId
            return (
              <Card key={entry.pluginId} className="flex min-w-0 flex-col gap-2 p-3">
                <div className="flex w-full items-center gap-2">
                  <Tile icon={pluginGlyph(name, display.description, entry.tags, entry.permissions, false)} className="size-10" />
                  <div className="flex min-w-0 flex-1 flex-col">
                    <button
                      type="button"
                      title={name}
                      className="truncate text-left text-sm font-medium text-foreground hover:text-accent-text"
                      onClick={() => onShowDetail(entry)}
                    >
                      {name}
                    </button>
                    <span className="truncate text-xs text-muted-foreground">{entry.author ? `v${entry.version} · ${entry.author}` : `v${entry.version}`}</span>
                  </div>
                  <IconButton icon={Info} label={t('pluginViewDetail')} onClick={() => onShowDetail(entry)} />
                </div>
                {/* 长简介收成三行，全文在详情面板。 */}
                <div className="flex-1">
                  <div className="line-clamp-3 break-words text-xs text-muted-foreground">{display.description}</div>
                </div>
                {entry.homepage ? (
                  <div className="flex min-w-0">
                    <ExtLink href={entry.homepage} short />
                  </div>
                ) : null}
                <div className="flex flex-wrap items-center gap-1">
                  <RiskBadge risk={riskOf(entry.permissions)} />
                  {yankedKey ? <Badge tone="destructive">{t(yankedKey)}</Badge> : null}
                  {installedYankedKey ? <Badge tone="destructive">{t('pluginInstalledVersionYanked', { label: t(installedYankedKey) })}</Badge> : null}
                  <div className="ml-auto flex items-center gap-1">
                    <FavoriteButton favorite={market.favorite(entry.pluginId)} />
                    <MarketActionButton
                      entry={entry}
                      action={marketAction(entry, installed, hostVersion)}
                      pending={installs.pending.has(entry.pluginId)}
                      disabled={stale}
                      onClick={() => void installs.install(entry, installed)}
                    />
                  </div>
                </div>
              </Card>
            )
          })}
        </div>
        {market.page.remaining > 0 ? (
          <div className="flex justify-center">
            <Button variant="outline" onClick={market.showMore}>
              {t('marketShowMore', { count: market.page.remaining })}
            </Button>
          </div>
        ) : null}
      </>
    )
  }

  return (
    <div className="flex w-full flex-col gap-3">
      <div className="flex w-full flex-wrap items-center gap-2">
        <div className="min-w-0 flex-[1_1_12rem]">
          <MarketSearchInput value={market.query} onChange={market.setQuery} />
        </div>
        <Select<MarketSort>
          className="w-40"
          value={market.sort}
          aria-label={t('marketSortLabel')}
          options={[
            { value: 'default', label: t('marketSortDefault') },
            { value: 'newest', label: t('marketSortNewest') },
            { value: 'favorites', label: t('marketSortFavorites') },
          ]}
          onValueChange={market.setSort}
        />
        <Button
          variant={market.favoritesOnly ? 'primary' : 'outline'}
          icon={Star}
          aria-pressed={market.favoritesOnly}
          disabled={!market.favoritesUsable}
          title={market.signedIn ? undefined : t('marketFavoriteLoginRequired')}
          onClick={market.toggleFavoritesOnly}
        >
          {t('marketFavoritesOnly')}
        </Button>
        <IconButton icon={RotateCw} label={t('marketRefreshTooltip')} loading={market.loading} disabled={market.loading || stale} onClick={onRefresh} />
      </div>
      {market.favoritesFailed ? <p className="text-xs text-muted-foreground">{t('marketFavoritesLoadFailed')}</p> : null}
      {installError ? <InstallFailure message={installError} onClose={onDismissError} /> : null}
      {body}
    </div>
  )
}
