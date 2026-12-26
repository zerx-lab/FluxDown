// 首页「多个插件可处理同一链接」（对应 GPUI `pages/resolver_conflicts.rs`）：每个待决定的站点一张卡，
// 点插件即设为默认；无法按站点解决的重叠与开发模式下的重复规则汇成一张列表。
// 已确认覆盖全部冲突插件的站点移出，待授权配对只在安装 / 启用提示里预告。

import { Info } from 'lucide-react'
import { useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { PluginDto } from '../../../../lib/rpc'
import { Badge, Button, Card, Icon, Tooltip, toast } from '../../../../ui'
import { ListCard } from './common'
import { pluginGlyph } from './glyph'
import { extensionErrorText } from './errors'
import { conflictReport, pluginDisplayName, siteResolution } from './logic'
import type { SiteDefaults } from './useSiteDefaults'

export function ResolverConflicts({
  plugins,
  defaults,
  devMode,
  stale,
}: {
  plugins: readonly PluginDto[]
  defaults: SiteDefaults
  devMode: boolean
  stale: boolean
}) {
  const t = useT()
  const [busySite, setBusySite] = useState<string | null>(null)
  const report = conflictReport(plugins)
  // 首次读取站点默认前不渲染站点卡，避免已处理的站点闪现。
  const openSites = defaults.loaded
    ? report.sites
        .map((group) => ({ group, resolution: siteResolution(group, defaults.entries) }))
        .filter(({ resolution }) => resolution.kind !== 'confirmed')
    : []
  const duplicates = devMode ? report.duplicates : []

  const name = (identity: string) => pluginDisplayName(plugins, identity)

  const choose = async (site: string, identity: string, candidates: string[]) => {
    if (busySite !== null) return
    setBusySite(site)
    try {
      await rpc.daemon.plugin.setSiteDefault({ site, identity, candidates })
    } catch (error) {
      toast.error(t('pluginSiteDefaultSaveFailed', { error: extensionErrorText(t, error) }))
    } finally {
      await defaults.refresh()
      setBusySite(null)
    }
  }

  const patternsHint = (items: readonly { identity: string; pattern: string }[]) => {
    const lines = [t('pluginResolverConflictPatterns'), ...items.map((item) => `${name(item.identity)}: ${item.pattern}`)]
    return (
      <Tooltip content={<div className="whitespace-pre-wrap [overflow-wrap:anywhere]">{lines.join('\n')}</div>}>
        <span tabIndex={0} role="img" className="inline-flex shrink-0 text-muted-foreground" aria-label={lines.join(' ')}>
          <Icon icon={Info} size="md" />
        </span>
      </Tooltip>
    )
  }

  return (
    <>
      {openSites.map(({ group, resolution }) => {
        const automatic = resolution.kind === 'automatic' ? resolution.identity : null
        const disabled = stale || busySite !== null
        return (
          <Card key={group.site} className="flex w-full flex-col gap-2 p-3">
            <div className="flex w-full items-start gap-2">
              <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                <div className="break-words text-sm font-medium text-foreground">
                  {t('pluginAskDefault', { site: group.site, count: group.plugins.length })}
                </div>
                <div className="text-xs text-muted-foreground">{t('pluginAskHint')}</div>
              </div>
              {automatic !== null ? <Badge tone="warning">{t('pluginSiteDefaultAutomatic')}</Badge> : null}
              {patternsHint(group.patterns)}
            </div>
            <div className="flex flex-wrap items-center gap-2">
              {group.plugins.map((identity) => {
                const plugin = plugins.find((item) => item.identity === identity)
                return (
                  <Button
                    key={identity}
                    variant="outline"
                    icon={plugin ? pluginGlyph(plugin.name, plugin.description, [], plugin.permissions, plugin.devMode) : undefined}
                    aria-pressed={identity === automatic}
                    className={identity === automatic ? 'max-w-full border-primary bg-nav-selected' : 'max-w-full'}
                    disabled={disabled}
                    onClick={() => void choose(group.site, identity, group.plugins)}
                  >
                    <span className="min-w-0 truncate">{name(identity)}</span>
                  </Button>
                )
              })}
              {automatic !== null ? (
                <Button
                  variant="primary"
                  loading={busySite === group.site}
                  disabled={disabled}
                  onClick={() => void choose(group.site, automatic, group.plugins)}
                >
                  {t('pluginSiteDefaultConfirm')}
                </Button>
              ) : null}
            </div>
          </Card>
        )
      })}
      {report.unscoped.length > 0 || duplicates.length > 0 ? (
        <ListCard>
          {report.unscoped.map((pair) => (
            <div key={JSON.stringify([pair.owner, pair.pattern, pair.other, pair.otherPattern])} className="flex items-center gap-2 p-3">
              <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                <div className="break-words text-sm font-medium text-foreground">
                  {t('pluginResolverConflictPair', { first: name(pair.owner), second: name(pair.other) })}
                </div>
                <div className="text-xs text-muted-foreground">{t('pluginResolverConflictAnyHint')}</div>
              </div>
              {patternsHint([
                { identity: pair.owner, pattern: pair.pattern },
                { identity: pair.other, pattern: pair.otherPattern },
              ])}
            </div>
          ))}
          {duplicates.length > 0 ? (
            <div className="flex flex-col gap-0.5 p-3">
              <div className="text-sm font-medium text-foreground">{t('pluginResolverConflictDuplicates')}</div>
              {duplicates.map((pair) => (
                <div key={JSON.stringify([pair.owner, pair.pattern, pair.otherPattern])} className="text-xs text-muted-foreground [overflow-wrap:anywhere]">
                  {`${name(pair.owner)}: ${pair.pattern} = ${pair.otherPattern}`}
                </div>
              ))}
            </div>
          ) : null}
        </ListCard>
      ) : null}
    </>
  )
}
