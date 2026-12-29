// 插件首页（对应 GPUI `pages/home.rs`）：三个子页入口、待用户决定的事项、已安装列表、专属插件与「高级」区
// （操作记录、开发模式与手动安装）。插件行固定三层：名称与版本、描述、状态与权限；操作在右侧，提示条在行下方。

import { Box, ChevronRight, Globe, Info, KeyRound, Package, RotateCw, Settings, Trash2 } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import { Link } from '@tanstack/react-router'
import { useMemo, useRef } from 'react'
import { useT } from '../../../../i18n'
import type { MarketEntryDto, PluginDto } from '../../../../lib/rpc'
import { useSyncPending } from '../../../../lib/syncData'
import { Button, Card, EmptyState, Icon, Input, InputWithAction, Switch } from '../../../../ui'
import { hasPluginSettings } from '../../../plugins/contributions'
import { SettingsKids, SettingsLinkRow, SettingsRow, SettingsSection, SettingsSwitchRow } from '../../kit/layout'
import { consentPending as syncConsentPending, pinPlugins } from '../account/syncScope'
import { ExtLink, IconButton, InstallFailure, ListCard, Notice, RiskBadge, SectionHeader, StatusDot, Tile } from './common'
import type { StatusTone } from './common'
import { pluginLoadFailureText } from './errors'
import { pluginGlyph } from './glyph'
import { availableUpdate, hasPendingConsent, installedVersionYanked, latestPerPlugin, yankedLabelKey } from './logic'
import type { PanelTab } from './PluginPanel'
import { PrivateSection } from './PrivateSection'
import { ResolverConflicts } from './ResolverConflicts'
import type { ComponentController } from './useComponents'
import { useHostVersion } from './useHostVersion'
import type { MarketCatalog } from './useMarketCatalog'
import type { MarketInstall } from './useMarketInstall'
import type { PluginOps } from './usePluginOps'
import type { PrivateCatalog } from './usePrivateCatalog'
import type { SiteDefaults } from './useSiteDefaults'

/** 子页入口卡：图标、标题与当前状态。 */
function HubCard({ tab, icon, title, status }: { tab: string; icon: LucideIcon; title: string; status: string }) {
  return (
    <Link
      to="/settings/$category"
      params={{ category: 'extensions' }}
      search={{ tab }}
      className="group min-w-[180px] flex-1 rounded-lg focus-visible:outline-2 focus-visible:outline-ring"
    >
      <Card className="flex h-full items-center gap-2 p-3 transition-colors group-hover:bg-row-hover group-active:bg-nav-selected">
        <Tile icon={icon} />
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="truncate text-sm font-medium text-foreground">{title}</span>
          <span className="truncate text-xs text-muted-foreground" title={status}>
            {status}
          </span>
        </span>
        <Icon icon={ChevronRight} size="sm" className="text-text-tertiary" />
      </Card>
    </Link>
  )
}

interface PluginRowProps {
  plugin: PluginDto
  update: MarketEntryDto | undefined
  /** 已装版本的撤回标签键。 */
  yankedKey: string | null
  updating: boolean
  disabled: boolean
  stale: boolean
  reloadError: string | undefined
  onCloseReloadError: () => void
  onOpen: (tab: PanelTab) => void
  onUpdate: (entry: MarketEntryDto) => void
  onReload: () => void
  onUninstall: () => void
  onToggle: (enabled: boolean) => void
}

function PluginRow({
  plugin,
  update,
  yankedKey,
  updating,
  disabled,
  stale,
  reloadError,
  onCloseReloadError,
  onOpen,
  onUpdate,
  onReload,
  onUninstall,
  onToggle,
}: PluginRowProps) {
  const t = useT()
  const loadFailed = plugin.loadStatus === 'Failed'
  const consentPending = !loadFailed && hasPendingConsent(plugin)
  const running = plugin.enabled && !loadFailed && !consentPending

  const states: { tone: StatusTone; key: string }[] = []
  if (loadFailed) states.push({ tone: 'destructive', key: 'pluginLoadStatusFailed' })
  if (plugin.disabledReason === 'Manual') states.push({ tone: 'muted', key: 'pluginDisabledManual' })
  if (plugin.disabledReason === 'CircuitBreaker') states.push({ tone: 'destructive', key: 'pluginDisabledCircuitBreaker' })
  if (plugin.disabledReason === 'Revoked') states.push({ tone: 'destructive', key: 'pluginDisabledRevoked' })
  if (consentPending) states.push({ tone: 'warning', key: 'pluginDisabledConsentRequired' })
  if (states.length === 0) {
    states.push(plugin.enabled ? { tone: 'success', key: 'pluginLoadStatusLoaded' } : { tone: 'muted', key: 'pluginDisabledManual' })
  }

  return (
    <div className="flex w-full flex-col gap-1 px-3 py-2 hover:bg-row-hover">
      <div className="flex w-full flex-wrap items-start gap-3">
        <Tile icon={pluginGlyph(plugin.name, plugin.description, [], plugin.permissions, plugin.devMode)} dimmed={!running} />
        <div className="flex min-w-0 flex-[1_1_180px] flex-col gap-0.5">
          <div className="flex flex-wrap items-center gap-2">
            <button type="button" className="min-w-0 break-words text-left text-sm font-medium text-foreground hover:underline" onClick={() => onOpen('overview')}>
              {plugin.name}
            </button>
            {plugin.version ? <span className="tabular text-xs text-muted-foreground">v{plugin.version}</span> : null}
            {plugin.source === 'private' ? <span className="rounded-full bg-muted px-2 py-0.5 text-caption font-medium text-muted-foreground">{t('privatePluginBadge')}</span> : null}
            {plugin.devMode ? <span className="rounded-full bg-muted px-2 py-0.5 text-caption font-medium text-muted-foreground">{t('pluginDevModeBadge')}</span> : null}
          </div>
          {plugin.description ? (
            <div className="truncate text-xs text-muted-foreground" title={plugin.description}>
              {plugin.description}
            </div>
          ) : null}
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            {states.map((state) => (
              <StatusDot key={state.key} tone={state.tone}>
                {t(state.key)}
              </StatusDot>
            ))}
            <RiskBadge risk={plugin.risk} />
            {plugin.homepage ? <ExtLink href={plugin.homepage} short /> : null}
          </div>
        </div>
        <div className="ml-auto flex shrink-0 flex-wrap items-center justify-end gap-1">
          {consentPending ? (
            // 待授权插件打开面板时自带授权区与确认底栏。
            <Button variant="primary" onClick={() => onOpen('overview')} disabled={disabled}>
              {t('pluginConsentButton')}
            </Button>
          ) : null}
          {!loadFailed && plugin.authSupported ? (
            <Button variant="outline" icon={KeyRound} onClick={() => onOpen('auth')} disabled={disabled}>
              {t('pluginAuthButton')}
            </Button>
          ) : null}
          {plugin.devMode ? <IconButton icon={RotateCw} label={t('pluginReloadTooltip')} onClick={onReload} disabled={disabled} /> : null}
          {!loadFailed && hasPluginSettings(plugin) ? (
            <IconButton icon={Settings} label={t('pluginSettingsTooltip')} onClick={() => onOpen('settings')} disabled={disabled} />
          ) : null}
          <IconButton icon={Info} label={t('pluginViewDetail')} onClick={() => onOpen('overview')} />
          <IconButton icon={Trash2} label={t('pluginUninstallTooltip')} onClick={onUninstall} disabled={disabled} destructive />
          <Switch
            checked={plugin.enabled && !loadFailed}
            disabled={disabled || loadFailed || consentPending}
            aria-label={plugin.name}
            onCheckedChange={onToggle}
            className="ml-1"
          />
        </div>
      </div>
      {loadFailed ? <Notice tone="destructive">{pluginLoadFailureText(t, plugin.loadDetail)}</Notice> : null}
      {reloadError ? <InstallFailure message={reloadError} onClose={onCloseReloadError} /> : null}
      {yankedKey ? <Notice tone="destructive">{t('pluginInstalledVersionYanked', { label: t(yankedKey) })}</Notice> : null}
      {update ? (
        <Notice
          tone="info"
          action={
            <Button variant="outline" loading={updating} disabled={stale || disabled || updating} onClick={() => onUpdate(update)}>
              {t(updating ? 'marketUpdatingButton' : 'marketUpdateButton')}
            </Button>
          }
        >
          {t('pluginUpdateAvailable', { version: update.version })}
        </Notice>
      ) : null}
    </div>
  )
}

export function HomePage({
  plugins,
  ops,
  market,
  privates,
  installs,
  defaults,
  components,
  stale,
  onOpenPlugin,
  onShowEntry,
}: {
  plugins: readonly PluginDto[]
  ops: PluginOps
  market: MarketCatalog
  privates: PrivateCatalog
  installs: MarketInstall
  defaults: SiteDefaults
  components: readonly ComponentController[]
  stale: boolean
  onOpenPlugin: (identity: string, tab: PanelTab) => void
  onShowEntry: (entry: MarketEntryDto) => void
}) {
  const t = useT()
  const fileInput = useRef<HTMLInputElement>(null)
  // 来自云同步、等待本机授权的插件置顶并给一条提示（授权本身仍在本页完成）。
  const { data: syncPending } = useSyncPending()
  const syncConsent = useMemo(() => syncConsentPending(syncPending, plugins.map((item) => item.identity)), [syncPending, plugins])
  const ordered = useMemo(() => pinPlugins(plugins, syncConsent.identities), [plugins, syncConsent])

  const hostVersion = useHostVersion()
  const publicById = useMemo(() => new Map(market.catalog.map((entry) => [entry.pluginId, entry])), [market.catalog])
  const privateById = useMemo(() => new Map(latestPerPlugin(privates.state.entries).map((entry) => [entry.pluginId, entry])), [privates.state.entries])
  const rows = ordered.map((plugin) => {
    // 私有商店安装的插件只对账私有目录（更新 / 撤回），公开目录对它不可见。
    const yanked = installedVersionYanked(plugin.source === 'private' ? privates.state.entries : market.entries, plugin)
    return {
      plugin,
      update: availableUpdate(plugin, publicById.get(plugin.identity), privateById.get(plugin.identity), hostVersion),
      yankedKey: yanked ? yankedLabelKey(yanked) : null,
    }
  })
  const updates = rows.filter((row) => row.update !== undefined).length

  const sites = defaults.entries.length
  const pendingSites = defaults.entries.filter((entry) => entry.automatic).length
  const sitesStatus =
    !defaults.loaded && sites === 0
      ? t('pluginHubSitesDesc')
      : sites === 0
        ? t('pluginHubSitesEmpty')
        : pendingSites === 0
          ? t('pluginHubSitesCount', { count: sites })
          : t('pluginHubSitesPending', { count: sites, pending: pendingSites })
  const missing = components.filter((component) => component.status?.source === 'none').map((component) => component.title)
  const partsStatus =
    missing.length > 0
      ? t('pluginHubPartsMissing', { names: missing.join(' / ') })
      : components.some((component) => component.status === undefined)
        ? t('componentsStatusLoading')
        : t('pluginHubPartsReady')

  const zipLabel =
    ops.zipPhase?.kind === 'uploading'
      ? t('webPluginUploading', { percent: Math.round(ops.zipPhase.fraction * 100) })
      : ops.zipPhase?.kind === 'installing'
        ? t('marketInstallingButton')
        : t('pluginChooseFile')

  return (
    <div className="flex w-full flex-col gap-3">
      <div className="flex w-full flex-wrap gap-3">
        <HubCard
          tab="market"
          icon={Package}
          title={t('marketSectionTitle')}
          status={updates > 0 ? t('pluginHubMarketUpdates', { count: updates }) : t('pluginHubMarketDesc')}
        />
        <HubCard tab="sites" icon={Globe} title={t('pluginHubSites')} status={sitesStatus} />
        <HubCard tab="components" icon={Box} title={t('settingsCatComponents')} status={partsStatus} />
      </div>

      <ResolverConflicts plugins={plugins} defaults={defaults} devMode={ops.devMode} stale={stale} />
      {syncConsent.count > 0 ? <Notice tone="warning">{t('syncConsentPendingHint', { count: syncConsent.count })}</Notice> : null}
      {ops.installError ? <InstallFailure message={ops.installError} onClose={ops.dismissInstallError} /> : null}

      <SectionHeader title={t('pluginSectionInstalled')} count={plugins.length} />
      {plugins.length === 0 ? (
        <EmptyState icon={Package} title={t('pluginsEmpty')} />
      ) : (
        <ListCard>
          {rows.map(({ plugin, update, yankedKey }) => (
            <PluginRow
              key={plugin.identity}
              plugin={plugin}
              update={update}
              yankedKey={yankedKey}
              updating={update !== undefined && installs.pending.has(update.pluginId)}
              disabled={stale || ops.busy.has(plugin.identity)}
              stale={stale}
              reloadError={ops.reloadErrors[plugin.identity]}
              onCloseReloadError={() => ops.clearReloadError(plugin.identity)}
              onOpen={(tab) => onOpenPlugin(plugin.identity, tab)}
              onUpdate={(entry) => void installs.install(entry, plugin)}
              onReload={() => void ops.reload(plugin)}
              onUninstall={() => void ops.uninstall(plugin)}
              onToggle={(enabled) => void ops.setEnabled(plugin, enabled)}
            />
          ))}
        </ListCard>
      )}

      <PrivateSection catalog={privates} installs={installs} plugins={plugins} stale={stale} onShowDetail={onShowEntry} />

      <div className="pt-3">
        <SettingsSection title={t('settingsGroupAdvanced')}>
          <SettingsLinkRow title={t('pluginActivityTitle')} description={t('pluginActivityDesc')} tab="activity" />
          <SettingsKids
            open={ops.devMode}
            row={
              <SettingsSwitchRow
                title={t('pluginDevModeSwitch')}
                description={t('pluginDevModeDesc')}
                checked={ops.devMode}
                onCheckedChange={ops.setDevMode}
              />
            }
          >
            <SettingsRow key="zip" title={t('pluginInstallFileTitle')} description={t('pluginInstallFileDesc')} compact>
              <input
                ref={fileInput}
                type="file"
                accept=".fxplug,.zip"
                hidden
                onChange={(event) => {
                  const file = event.target.files?.[0]
                  event.target.value = ''
                  if (file) void ops.installZip(file)
                }}
              />
              <Button variant="outline" loading={ops.zipPhase !== null} disabled={stale} onClick={() => fileInput.current?.click()}>
                {zipLabel}
              </Button>
            </SettingsRow>
            <SettingsRow key="folder" title={t('pluginInstallFolderTitle')} description={t('webPluginInstallDirHint')} vertical>
              <InputWithAction
                input={
                  <Input
                    value={ops.devDir}
                    aria-label={t('pluginInstallDirLabel')}
                    placeholder={t('pluginInstallDirPlaceholder')}
                    disabled={ops.installingDir}
                    autoCapitalize="off"
                    autoCorrect="off"
                    spellCheck={false}
                    onChange={(event) => ops.setDevDir(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.key === 'Enter') void ops.installDir()
                    }}
                  />
                }
                action={
                  <Button variant="primary" loading={ops.installingDir} disabled={stale || ops.devDir.trim() === ''} onClick={() => void ops.installDir()}>
                    {t('pluginInstallDirButton')}
                  </Button>
                }
              />
            </SettingsRow>
          </SettingsKids>
        </SettingsSection>
      </div>
    </div>
  )
}
