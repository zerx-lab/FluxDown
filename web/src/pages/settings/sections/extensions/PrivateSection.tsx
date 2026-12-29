// 首页「专属插件」分区（对应 GPUI `pages/private_plugins.rs`）：未登录 = 登录提示、已登录无授权 = 整区隐藏、
// 加载 / 错误 = 标题 + 状态 + 重试。权限确认与安装后授权和公开市场共用（`useMarketInstall`）。

import { Info, Search } from 'lucide-react'
import { useMemo, useState } from 'react'
import { useI18n } from '../../../../i18n'
import type { PluginDto } from '../../../../lib/rpc'
import { Badge, Button, Card, EmptyState, Spinner } from '../../../../ui'
import { LoginDialog } from '../account/AuthDialogs'
import { ExtLink, IconButton, ListCard, MarketActionButton, MarketSearchInput, RiskBadge, SectionHeader, StatusLine, Tile } from './common'
import { pluginGlyph } from './glyph'
import {
  filterPrivate,
  installedVersionYanked,
  latestPerPlugin,
  localizedMarketEntry,
  marketAction,
  pageOf,
  privateExpiryText,
  privateSearchVisible,
  privateSectionView,
  riskOf,
  shortDate,
  yankedLabelKey,
} from './logic'
import { useHostVersion } from './useHostVersion'
import type { MarketInstall } from './useMarketInstall'
import type { PrivateCatalog } from './usePrivateCatalog'
import type { MarketEntryDto } from '../../../../lib/rpc'

export function PrivateSection({
  catalog,
  installs,
  plugins,
  stale,
  onShowDetail,
}: {
  catalog: PrivateCatalog
  installs: MarketInstall
  plugins: readonly PluginDto[]
  stale: boolean
  onShowDetail: (entry: MarketEntryDto) => void
}) {
  const { t, locale } = useI18n()
  const [loginOpen, setLoginOpen] = useState(false)
  const hostVersion = useHostVersion()
  const installedById = useMemo(() => new Map(plugins.map((plugin) => [plugin.identity, plugin])), [plugins])
  const entries = useMemo(() => latestPerPlugin(catalog.state.entries), [catalog.state.entries])
  const view = privateSectionView(catalog.state)
  const login = loginOpen ? <LoginDialog onClose={() => setLoginOpen(false)} /> : null

  if (view === 'hidden') return login

  let body
  if (view === 'loading') {
    body = (
      <div className="flex items-center gap-2 pl-4 text-xs text-muted-foreground">
        <Spinner size="md" />
        {t('privatePluginsLoading')}
      </div>
    )
  } else if (view === 'error') {
    body = (
      <div className="flex items-center gap-2 pl-4">
        <StatusLine>{t('privatePluginsLoadFailed')}</StatusLine>
        <Button variant="outline" disabled={stale} onClick={() => void catalog.retry()}>
          {t('privatePluginsRetry')}
        </Button>
      </div>
    )
  } else if (view === 'signIn') {
    body = (
      <Card className="flex w-full flex-wrap items-center justify-between gap-3 p-3">
        <span className="min-w-0 flex-1 break-words text-xs text-muted-foreground">{t('privatePluginsSignInHint')}</span>
        <Button variant="primary" disabled={stale} onClick={() => setLoginOpen(true)}>
          {t('accountLogin')}
        </Button>
      </Card>
    )
  } else {
    const searchVisible = privateSearchVisible(entries.length)
    const { visible, remaining } = pageOf(filterPrivate(entries, searchVisible ? catalog.query : ''), catalog.limit)
    body = (
      <>
        {searchVisible ? <MarketSearchInput value={catalog.query} onChange={catalog.setQuery} /> : null}
        {visible.length === 0 ? (
          <EmptyState icon={Search} title={t('marketSearchNoResult')} />
        ) : (
          <ListCard>
            {visible.map((entry) => {
              const installed = installedById.get(entry.pluginId)
              const installedYanked = installed ? installedVersionYanked(catalog.state.entries, installed) : null
              const installedYankedKey = installedYanked ? yankedLabelKey(installedYanked) : null
              const yankedKey = yankedLabelKey(entry.yanked)
              const display = localizedMarketEntry(entry, locale)
              const name = display.name || entry.pluginId
              const expires = privateExpiryText(entry.expiresAt, (date) => shortDate(locale, date))
              return (
                <div key={entry.pluginId} className="flex flex-wrap items-start gap-3 p-3 hover:bg-row-hover">
                  <Tile icon={pluginGlyph(name, display.description, entry.tags, entry.permissions, false)} className="size-10" />
                  <div className="flex min-w-0 flex-[1_1_180px] flex-col gap-0.5">
                    <div className="flex flex-wrap items-center gap-2">
                      <button type="button" className="min-w-0 truncate text-left text-sm font-medium text-foreground hover:text-accent-text" onClick={() => onShowDetail(entry)}>
                        {name}
                      </button>
                      <span className="tabular text-xs text-muted-foreground">v{entry.version}</span>
                      <Badge tone="accent">{t('privatePluginBadge')}</Badge>
                      {yankedKey ? <Badge tone="destructive">{t(yankedKey)}</Badge> : null}
                      {installedYankedKey ? <Badge tone="destructive">{t('pluginInstalledVersionYanked', { label: t(installedYankedKey) })}</Badge> : null}
                    </div>
                    {display.description ? <div className="break-words text-xs text-muted-foreground">{display.description}</div> : null}
                    <div className="flex min-w-0 flex-wrap items-center gap-2 pt-0.5">
                      <RiskBadge risk={riskOf(entry.permissions)} />
                      {entry.author ? <span className="min-w-0 truncate text-xs text-muted-foreground">{entry.author}</span> : null}
                      {expires ? <span className="text-xs text-muted-foreground">{t('privatePluginExpires', { date: expires })}</span> : null}
                      {entry.homepage ? <ExtLink href={entry.homepage} short /> : null}
                    </div>
                  </div>
                  <div className="ml-auto flex shrink-0 items-center gap-1">
                    <IconButton icon={Info} label={t('pluginViewDetail')} onClick={() => onShowDetail(entry)} />
                    <MarketActionButton
                      entry={entry}
                      action={marketAction(entry, installed, hostVersion)}
                      pending={installs.pending.has(entry.pluginId)}
                      disabled={stale}
                      onClick={() => void installs.install(entry, installed)}
                    />
                  </div>
                </div>
              )
            })}
          </ListCard>
        )}
        {remaining > 0 ? (
          <div className="flex justify-center">
            <Button variant="outline" onClick={catalog.showMore}>
              {t('marketShowMore', { count: remaining })}
            </Button>
          </div>
        ) : null}
      </>
    )
  }

  return (
    <section className="flex w-full flex-col gap-2">
      <SectionHeader title={t('privatePluginsTitle')} hint={view === 'list' ? t('privatePluginsDesc') : undefined} />
      {body}
      {login}
    </section>
  )
}
