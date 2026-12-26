// 「默认插件」子页（对应 GPUI `crates/extensions/src/pages/site_defaults.rs`）：多个插件命中同一站点时记住的选择。
// `automatic` 条目 = 无人值守下载自动选定、尚未确认（普通下载仍会询问），可在此确认。
// 每次进入子页 / 插件列表变化 / 每次变更后重新拉取。

import { Package, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { PluginDto } from '../../../../lib/rpc'
import { Badge, Button, EmptyState, Select, toast } from '../../../../ui'
import { IconButton, ListCard } from './common'
import { extensionErrorText } from './errors'
import { pluginDisplayName } from './logic'
import type { SiteDefaults } from './useSiteDefaults'

export function SiteDefaultsPage({ plugins, defaults, stale }: { plugins: readonly PluginDto[]; defaults: SiteDefaults; stale: boolean }) {
  const t = useT()
  const { entries, loaded, refresh } = defaults
  const [busySite, setBusySite] = useState<string | null>(null)

  const mutate = async (site: string, identity: string | null) => {
    if (busySite !== null) return
    setBusySite(site)
    try {
      await rpc.daemon.plugin.setSiteDefault({ site, identity })
    } catch (error) {
      toast.error(t('pluginSiteDefaultSaveFailed', { error: extensionErrorText(t, error) }))
    } finally {
      await refresh()
      setBusySite(null)
    }
  }

  return (
    <div className="flex w-full flex-col gap-3">
      <p className="text-xs text-muted-foreground">{t('pluginSiteDefaultsDesc')}</p>
      {entries.length === 0 ? (
        // 首次读取在途：不闪空状态。
        loaded ? <EmptyState icon={Package} title={t('pluginSiteDefaultsEmpty')} /> : null
      ) : (
        <ListCard>
          {entries.map((entry) => {
            const disabled = stale || busySite !== null
            return (
              <div key={entry.site} className="flex flex-wrap items-center gap-x-2 gap-y-2 px-3 py-2 hover:bg-row-hover">
                <div className="flex min-w-0 flex-[1_1_12rem] flex-col gap-0.5">
                  <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span className="min-w-0 break-all text-sm font-medium text-foreground">{entry.site}</span>
                    {entry.automatic ? <Badge tone="warning">{t('pluginSiteDefaultAutomatic')}</Badge> : null}
                  </div>
                  {entry.automatic ? <div className="text-xs text-muted-foreground">{t('pluginSiteDefaultAutomaticHint')}</div> : null}
                </div>
                <div className="ml-auto flex min-w-0 items-center gap-2">
                  <Select
                    className="w-[168px]"
                    aria-label={entry.site}
                    value={entry.identity}
                    disabled={disabled}
                    options={entry.candidates.map((identity) => ({ value: identity, label: pluginDisplayName(plugins, identity) }))}
                    onValueChange={(identity) => {
                      if (identity !== entry.identity) void mutate(entry.site, identity)
                    }}
                  />
                  {entry.automatic ? (
                    <Button variant="primary" disabled={disabled} onClick={() => void mutate(entry.site, entry.identity)}>
                      {t('pluginSiteDefaultConfirm')}
                    </Button>
                  ) : null}
                  <IconButton icon={Trash2} label={t('pluginSiteDefaultRemove')} onClick={() => void mutate(entry.site, null)} disabled={disabled} destructive />
                </div>
              </div>
            )
          })}
        </ListCard>
      )}
    </div>
  )
}
