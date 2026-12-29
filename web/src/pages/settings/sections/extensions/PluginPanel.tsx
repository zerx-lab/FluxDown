// 插件详情面板（对应 GPUI `components/panel.rs`）：从右侧滑入，合并概览、设置、登录、授权与操作记录。
// 分区首次访问才挂载，之后保持挂载以保留表单输入与登录会话；授权或设置保存在途时不允许关闭。

import { useState } from 'react'
import type { ReactNode } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { MarketEntryDto, PluginDto } from '../../../../lib/rpc'
import { Badge, Button, SegmentedTabs, Sheet, toast } from '../../../../ui'
import { activeSettingsViewOf, hasPluginSettings } from '../../../plugins/contributions'
import { MarketActionButton, RiskBadge, Tile } from './common'
import { pluginGlyph } from './glyph'
import { shortDate } from './logic'
import { detailFromMarket, detailFromPlugin } from './detail'
import type { PluginDetail } from './detail'
import { extensionErrorText } from './errors'
import { localizedMarketEntry, marketAction, privateExpiryText, yankedLabelKey } from './logic'
import { PluginAudit } from './PluginAudit'
import { PluginAuthSection } from './PluginAuth'
import { ConsentFooter, ConsentSection } from './PluginConsent'
import type { ConsentView } from './PluginConsent'
import { PluginOverview } from './PluginOverview'
import { PluginSettingsSection } from './PluginSettings'
import type { SettingsSubTab } from './PluginSettings'
import { useHostVersion } from './useHostVersion'
import type { MarketConfirm } from './useMarketInstall'

export type PanelTab = 'overview' | 'settings' | 'auth' | 'activity'

const TAB_KEYS: Record<PanelTab, string> = {
  overview: 'pluginPanelOverview',
  settings: 'pluginSettingsTooltip',
  auth: 'pluginAuthButton',
  activity: 'pluginActivityTitle',
}

function PanelSheet({
  detail,
  devMode = false,
  locked = false,
  footer,
  onClose,
  children,
}: {
  detail: PluginDetail
  devMode?: boolean
  locked?: boolean
  footer: ReactNode
  onClose: () => void
  children: ReactNode
}) {
  const t = useT()
  const yankedKey = yankedLabelKey(detail.yanked)
  return (
    <Sheet
      open
      onOpenChange={(open) => !open && !locked && onClose()}
      className="w-[min(480px,100vw)]"
      bodyClassName="flex flex-col overflow-hidden"
      title={
        <span className="flex min-w-0 items-start gap-3 py-1">
          <Tile icon={pluginGlyph(detail.name, detail.description, detail.tags, detail.permissions, devMode)} className="size-11" />
          <span className="flex min-w-0 flex-1 flex-col gap-1">
            <span className="truncate text-sm font-medium">{detail.name}</span>
            <span className="flex flex-wrap items-center gap-2 text-xs font-normal text-muted-foreground">
              {detail.version ? <span className="tabular">v{detail.version}</span> : null}
              <RiskBadge risk={detail.risk} />
              {yankedKey ? <Badge tone="destructive">{t(yankedKey)}</Badge> : null}
            </span>
          </span>
        </span>
      }
      footer={footer}
    >
      {children}
    </Sheet>
  )
}

export function InstalledPanel({
  plugin,
  initialTab,
  consent: withConsent,
  stale,
  busy,
  onUninstall,
  onFeedback,
  onClose,
}: {
  plugin: PluginDto
  initialTab: PanelTab
  /** 打开时插件待授权：概览带授权区，底栏换成授权确认。 */
  consent: boolean
  stale: boolean
  busy: boolean
  onUninstall: () => void
  onFeedback: () => void
  onClose: () => void
}) {
  const t = useT()
  const failed = plugin.loadStatus === 'Failed'
  const tabs: PanelTab[] = ['overview']
  if (!failed && hasPluginSettings(plugin)) tabs.push('settings')
  if (!failed && plugin.authSupported) tabs.push('auth')
  tabs.push('activity')

  const [picked, setPicked] = useState(initialTab)
  const tab = tabs.includes(picked) ? picked : 'overview'
  const [visited, setVisited] = useState<ReadonlySet<PanelTab>>(() => new Set<PanelTab>([tab]))
  const select = (next: PanelTab) => {
    setPicked(next)
    setVisited((current) => (current.has(next) ? current : new Set(current).add(next)))
  }

  const settingsView = activeSettingsViewOf(plugin)
  const [subTab, setSubTab] = useState<SettingsSubTab>(settingsView ? 'view' : 'basic')
  const showsForm = tab === 'settings' && plugin.settings.length > 0 && (!settingsView || subTab === 'basic')
  const [saveSlot, setSaveSlot] = useState<HTMLDivElement | null>(null)
  const [saving, setSaving] = useState(false)
  const [granting, setGranting] = useState(false)

  const consent: ConsentView | null = withConsent
    ? {
        title: t('pluginConsentTitle', { name: plugin.name }),
        permissions: plugin.permissions,
        networkHosts: plugin.networkHosts,
        pageScripts: plugin.contributions.pageScripts,
        risk: plugin.risk,
        okLabel: t('pluginConsentGrant'),
      }
    : null

  /** 以插件**完整** requested 集合调用 `daemon.plugin.consent`。 */
  const grant = async () => {
    if (granting) return
    setGranting(true)
    try {
      await rpc.daemon.plugin.consent({ identity: plugin.identity, permissions: plugin.permissions, networkHosts: plugin.networkHosts })
      onClose()
    } catch (error) {
      toast.error(t('pluginConsentFailed', { message: extensionErrorText(t, error) }))
    } finally {
      setGranting(false)
    }
  }

  let footer: ReactNode
  if (consent) {
    footer = <ConsentFooter consent={consent} loading={granting} onCancel={onClose} onOk={() => void grant()} />
  } else if (showsForm) {
    footer = <div ref={setSaveSlot} className="flex justify-end" />
  } else {
    footer = (
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Button variant="outline" onClick={onFeedback}>
          {t('plugFeedbackTitle')}
        </Button>
        <Button variant="outline" className="text-destructive" disabled={stale || busy} title={t('pluginUninstallMsg', { name: plugin.name })} onClick={onUninstall}>
          {t('pluginUninstallTooltip')}
        </Button>
      </div>
    )
  }

  return (
    <PanelSheet detail={detailFromPlugin(plugin)} devMode={plugin.devMode} locked={granting || saving} footer={footer} onClose={onClose}>
      {tabs.length > 1 ? (
        <div className="flex shrink-0 px-4 pb-2">
          <SegmentedTabs items={tabs.map((value) => ({ value, label: t(TAB_KEYS[value]) }))} value={tab} onValueChange={select} />
        </div>
      ) : null}
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-2">
        <div hidden={tab !== 'overview'} className="flex flex-col gap-3">
          {consent ? <ConsentSection consent={consent} /> : null}
          {visited.has('overview') ? (
            <PluginOverview detail={detailFromPlugin(plugin)} plugin={plugin} stale={stale} hideAccess={consent !== null} />
          ) : null}
        </div>
        {visited.has('settings') && tabs.includes('settings') ? (
          <div hidden={tab !== 'settings'}>
            <PluginSettingsSection
              plugin={plugin}
              subTab={subTab}
              onSubTabChange={setSubTab}
              footer={tab === 'settings' ? saveSlot : null}
              onSavingChange={setSaving}
              onClose={onClose}
            />
          </div>
        ) : null}
        {visited.has('auth') && tabs.includes('auth') ? (
          <div hidden={tab !== 'auth'}>
            <PluginAuthSection plugin={plugin} onClose={onClose} />
          </div>
        ) : null}
        {visited.has('activity') ? (
          <div hidden={tab !== 'activity'}>
            <PluginAudit initialIdentity={plugin.identity} compact />
          </div>
        ) : null}
      </div>
    </PanelSheet>
  )
}

/** 市场 / 专属目录条目：只有概览；`confirm` 非空时为安装前确认。 */
export function MarketPanel({
  entry,
  installed,
  pending,
  stale,
  locale,
  confirm,
  onInstall,
  onClose,
}: {
  entry: MarketEntryDto
  installed: PluginDto | undefined
  pending: boolean
  stale: boolean
  locale: string
  confirm?: MarketConfirm
  onInstall: () => void
  onClose: () => void
}) {
  const t = useT()
  const hostVersion = useHostVersion()
  const detail = detailFromMarket(localizedMarketEntry(entry, locale))
  // 权限与网站已由授权区完整展示时，概览不重复。
  const hideAccess =
    confirm !== undefined &&
    detail.permissions.every((permission) => confirm.view.permissions.includes(permission)) &&
    detail.networkHosts.every((host) => confirm.view.networkHosts.includes(host))
  const expires = privateExpiryText(entry.expiresAt, (date) => shortDate(locale, date))
  const footer = confirm ? (
    <ConsentFooter consent={confirm.view} onCancel={() => confirm.answer(false)} onOk={() => confirm.answer(true)} />
  ) : (
    <div className="flex flex-wrap items-center justify-end gap-2">
      {expires ? <span className="mr-auto min-w-0 break-words text-xs text-muted-foreground">{t('privatePluginExpires', { date: expires })}</span> : null}
      <MarketActionButton entry={entry} action={marketAction(entry, installed, hostVersion)} pending={pending} disabled={stale} onClick={onInstall} />
    </div>
  )
  return (
    <PanelSheet detail={detail} footer={footer} onClose={confirm ? () => confirm.answer(false) : onClose}>
      <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-4 py-2">
        {confirm ? <ConsentSection consent={confirm.view} /> : null}
        <PluginOverview detail={detail} stale={stale} hideAccess={hideAccess} />
      </div>
    </PanelSheet>
  )
}
