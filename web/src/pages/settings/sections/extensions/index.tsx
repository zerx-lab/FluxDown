// 设置 · 插件（对应 GPUI `crates/extensions`）：首页 + 市场 / 默认插件 / 组件 / 操作记录子页（`?tab=`）。
// 目录、安装流程与组件进度等状态放在这里，切换子页不丢；详情面板与对话框也由此承载。

import { useNavigate, useSearch } from '@tanstack/react-router'
import { useEffect, useState } from 'react'
import { useI18n } from '../../../../i18n'
import { useAgent, useConnection, useDaemon } from '../../../../lib/rpc'
import type { DaemonSnapshot, MarketEntryDto, PluginDto } from '../../../../lib/rpc'
import { ConfirmFooter, Dialog } from '../../../../ui'
import { SettingsPage } from '../../kit/layout'
import { ComponentsPage } from './ComponentsPage'
import { HomePage } from './HomePage'
import { hasPendingConsent, isPrivateEntry, liveDialogPlugins } from './logic'
import { MarketSection } from './MarketSection'
import { PluginAudit } from './PluginAudit'
import { PluginFeedbackDialog } from './PluginFeedbackDialog'
import type { FeedbackPlugin } from './PluginFeedbackDialog'
import { InstalledPanel, MarketPanel } from './PluginPanel'
import type { PanelTab } from './PluginPanel'
import { SiteDefaultsPage } from './SiteDefaultsPage'
import { COMPONENT_TITLE_KEYS, useComponent, useComponentMirror } from './useComponents'
import { useMarketCatalog } from './useMarketCatalog'
import { useMarketInstall } from './useMarketInstall'
import { usePluginOps } from './usePluginOps'
import { usePrivateCatalog } from './usePrivateCatalog'
import { useSiteDefaults } from './useSiteDefaults'

const EMPTY_PLUGINS: PluginDto[] = []
const selectPlugins = (daemon: DaemonSnapshot) => daemon.plugins
const selectDaemonConnected = (snapshot: { daemonConnected: boolean }) => snapshot.daemonConnected

type Page = 'home' | 'market' | 'sites' | 'components' | 'activity'

/** 打开中的详情面板；`seq` 每次打开递增，让面板内部状态从头开始。 */
type PanelRequest = { seq: number } & (
  | { kind: 'installed'; identity: string; tab: PanelTab; consent: boolean }
  | { kind: 'market'; entry: MarketEntryDto }
)

export function ExtensionsSettings() {
  const { t, locale } = useI18n()
  const { tab } = useSearch({ strict: false })
  const navigate = useNavigate()
  const page: Page = tab === 'market' || tab === 'sites' || tab === 'components' || tab === 'activity' ? tab : 'home'

  // 写操作在连接未就绪 / daemon 断开时禁用（对应 GPUI controller 的 stale）。
  const phase = useConnection().phase
  const daemonConnected = useAgent(selectDaemonConnected, true)
  const stale = phase !== 'ready' || !daemonConnected

  const plugins = useDaemon(selectPlugins, EMPTY_PLUGINS)
  const [panel, setPanel] = useState<PanelRequest | null>(null)
  const [feedback, setFeedback] = useState<FeedbackPlugin | null>(null)

  const openPlugin = (identity: string, tab: PanelTab, consent: boolean) =>
    setPanel((current) => ({ seq: (current?.seq ?? 0) + 1, kind: 'installed', identity, tab, consent }))
  const showEntry = (entry: MarketEntryDto) => setPanel((current) => ({ seq: (current?.seq ?? 0) + 1, kind: 'market', entry }))
  const closePanel = () => setPanel(null)

  const ops = usePluginOps(plugins, (identity) => openPlugin(identity, 'overview', true))
  // 市场目录决定首页的「可更新 / 已撤回」提示，首页也需要加载。
  const market = useMarketCatalog(page === 'home' || page === 'market' ? page : null, stale, ops.onInstallFailed)
  const privates = usePrivateCatalog(page === 'home', stale)
  const installs = useMarketInstall({
    onInstalled: ops.onInstalled,
    onInstallFailed: ops.onInstallFailed,
    reloadCatalog: (entry) => (isPrivateEntry(entry) ? privates.reload() : market.load()),
  })
  const defaults = useSiteDefaults(plugins, page === 'home' || page === 'sites' ? page : null)
  const ffmpeg = useComponent('ffmpeg', stale, page === 'components')
  const ytdlp = useComponent('ytdlp', stale, page === 'components')
  const components = [ffmpeg, ytdlp]
  const mirror = useComponentMirror(stale)

  // 面板只存插件 identity，内容永远取自最新快照（启停 / 更新 / 授权变化即时反映）；
  // 插件被卸载则关闭，授权面板在待授权集合清空（别处已授权）后关闭。
  const shownIdentity = panel?.kind === 'installed' ? panel.identity : null
  const consentIdentity = panel?.kind === 'installed' && panel.consent ? panel.identity : null
  const live = liveDialogPlugins(plugins, { detail: shownIdentity, settings: null, auth: null, consent: consentIdentity })
  const gone = (shownIdentity !== null && live.detail === null) || (consentIdentity !== null && live.consent === null)
  useEffect(() => {
    if (gone) setPanel(null)
  }, [gone])

  const installedOf = (entry: MarketEntryDto) => plugins.find((plugin) => plugin.identity === entry.pluginId)

  let shown = null
  if (installs.confirm) {
    const confirm = installs.confirm
    shown = (
      <MarketPanel
        key={`confirm:${confirm.entry.pluginId}`}
        entry={confirm.entry}
        installed={installedOf(confirm.entry)}
        pending={false}
        stale={stale}
        locale={locale}
        confirm={confirm}
        onInstall={closePanel}
        onClose={closePanel}
      />
    )
  } else if (panel?.kind === 'market') {
    const entry = panel.entry
    shown = (
      <MarketPanel
        key={panel.seq}
        entry={entry}
        installed={installedOf(entry)}
        pending={installs.pending.has(entry.pluginId)}
        stale={stale}
        locale={locale}
        onInstall={() => {
          closePanel()
          void installs.install(entry, installedOf(entry))
        }}
        onClose={closePanel}
      />
    )
  } else if (panel?.kind === 'installed' && live.detail && !gone) {
    const plugin = live.detail
    shown = (
      <InstalledPanel
        key={panel.seq}
        plugin={plugin}
        initialTab={panel.tab}
        consent={panel.consent}
        stale={stale}
        busy={ops.busy.has(plugin.identity)}
        onUninstall={() => void ops.uninstall(plugin)}
        onFeedback={() =>
          setFeedback({
            identity: plugin.identity,
            version: plugin.version,
            localOnly: plugin.source === 'private' || plugin.devMode,
            loadStatus: plugin.loadStatus === 'Loaded' || plugin.loadStatus === 'Failed' ? plugin.loadStatus : null,
          })
        }
        onClose={closePanel}
      />
    )
  }

  return (
    <>
      <SettingsPage
        title={t('setPagePlugins')}
        subpages={[
          {
            id: 'market',
            label: t('marketSectionTitle'),
            content: (
              <MarketSection
                market={market}
                installs={installs}
                plugins={plugins}
                stale={stale}
                installError={ops.installError}
                onDismissError={ops.dismissInstallError}
                onRefresh={() => {
                  void market.load()
                  privates.refresh()
                }}
                onShowDetail={showEntry}
              />
            ),
          },
          { id: 'sites', label: t('pluginHubSites'), content: <SiteDefaultsPage plugins={plugins} defaults={defaults} stale={stale} /> },
          { id: 'components', label: t('settingsCatComponents'), content: <ComponentsPage components={components} mirror={mirror} stale={stale} /> },
          { id: 'activity', label: t('pluginActivityTitle'), content: <PluginAudit />, wide: true },
        ]}
      >
        <HomePage
          plugins={plugins}
          ops={ops}
          market={market}
          privates={privates}
          installs={installs}
          defaults={defaults}
          components={components}
          stale={stale}
          onOpenPlugin={(identity, tab) => {
            const plugin = plugins.find((item) => item.identity === identity)
            // 待授权插件打开面板时一并带上授权区。
            openPlugin(identity, tab, plugin !== undefined && plugin.loadStatus !== 'Failed' && hasPendingConsent(plugin))
          }}
          onShowEntry={showEntry}
        />
      </SettingsPage>
      {shown}
      {feedback ? <PluginFeedbackDialog plugin={feedback} onClose={() => setFeedback(null)} /> : null}
      <Dialog
        open={ops.missing !== null}
        onOpenChange={(open) => !open && ops.dismissMissing()}
        title={t('pluginDepsMissingTitle')}
        description={
          ops.missing
            ? t('pluginDepsMissingBody', {
                components: ops.missing
                  .map((name) => (name === 'ffmpeg' || name === 'ytdlp' ? t(COMPONENT_TITLE_KEYS[name]) : name))
                  .join(', '),
              })
            : undefined
        }
        size="sm"
        footer={
          <ConfirmFooter
            cancelLabel={t('pluginDepsLater')}
            okLabel={t('pluginDepsGoToComponents')}
            onCancel={ops.dismissMissing}
            onOk={() => {
              ops.dismissMissing()
              closePanel()
              void navigate({ to: '/settings/$category', params: { category: 'extensions' }, search: { tab: 'components' } })
            }}
          />
        }
      />
    </>
  )
}
