// 详情面板的「概览」分区（对应 GPUI `components/plugin_detail.rs`）：已安装插件与市场条目共用——
// 描述、权限、访问的网站、页面脚本、归档规则、云同步、插件信息与使用须知。

import { AppWindow, CircleUser, ClipboardList, Code, Download, Film, Folder, Moon, Search, Shield, Zap } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { useT } from '../../../../i18n'
import { cn } from '../../../../lib/cn'
import { rpc } from '../../../../lib/rpc'
import type { PluginArchiveRulesDto, PluginDto, PluginPageScriptDeclDto } from '../../../../lib/rpc'
import { Badge, Button, Icon, toast } from '../../../../ui'
import { ExtLink } from './common'
import type { PluginDetail } from './detail'
import { permissionKeys } from './logic'
import { PluginSyncToggles } from './PluginSyncToggles'

/** 权限图标；`hot` 表示高风险能力（着强调色）。 */
const PERMISSION_ICONS: Record<string, { icon: LucideIcon; hot?: boolean }> = {
  desktop: { icon: AppWindow, hot: true },
  auth: { icon: CircleUser },
  tasks: { icon: ClipboardList },
  browserRules: { icon: Search },
  intercept: { icon: Zap },
  pageScripts: { icon: Code },
  ffmpeg: { icon: Film },
  ytdlp: { icon: Download },
  background: { icon: Moon },
  archive: { icon: Folder },
}

export function PanelSectionTitle({ children }: { children: ReactNode }) {
  return <div className="pt-2 text-caption font-medium text-text-tertiary">{children}</div>
}

/** 权限行：图标 + 名称 + 说明；授权区与概览共用。 */
export function PermissionRows({ permissions }: { permissions: readonly string[] }) {
  const t = useT()
  return (
    <>
      {permissions.map((permission) => {
        const keys = permissionKeys(permission)
        const glyph = PERMISSION_ICONS[permission]
        return (
          <div key={permission} className="flex w-full items-start gap-2">
            <Icon icon={glyph?.icon ?? Shield} size="md" className={cn('mt-0.5', glyph?.hot ? 'text-warning' : 'text-muted-foreground')} />
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <div className="break-words text-sm font-medium text-foreground">{keys ? t(keys.name) : permission}</div>
              <div className="text-xs text-muted-foreground">{t(keys ? keys.desc : 'pluginPermUnknownDesc')}</div>
            </div>
          </div>
        )
      })}
    </>
  )
}

/** 网络主机胶囊；未声明时给出说明。 */
export function HostChips({ hosts }: { hosts: readonly string[] }) {
  const t = useT()
  if (hosts.length === 0) return <div className="text-xs text-muted-foreground">{t('pluginConsentNoNetworkHosts')}</div>
  return (
    <div className="flex flex-wrap gap-1">
      {hosts.map((host) => (
        <Badge key={host} className="max-w-full break-all">
          {host}
        </Badge>
      ))}
    </div>
  )
}

/** 页面脚本行：标题 + 匹配站点。 */
export function PageScripts({ scripts }: { scripts: readonly PluginPageScriptDeclDto[] }) {
  return (
    <>
      {scripts.map((script) => (
        <div key={script.id} className="flex w-full flex-col gap-0.5">
          <div className="text-sm font-medium text-foreground">{script.title}</div>
          <div className="break-all text-xs text-muted-foreground">{script.matches.join(', ')}</div>
        </div>
      ))}
    </>
  )
}

function InfoRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex w-full items-baseline gap-3">
      <div className="w-24 shrink-0 text-xs text-muted-foreground">{label}</div>
      <div className="min-w-0 flex-1 break-words text-sm text-foreground">{children}</div>
    </div>
  )
}

/** 声明了归档规则的已安装插件：规则状态与手动刷新。 */
function ArchiveRules({ plugin, stale }: { plugin: PluginDto; stale: boolean }) {
  const t = useT()
  const [status, setStatus] = useState<PluginArchiveRulesDto | null>(null)
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState<'success' | 'error' | null>(null)
  const request = useRef(0)

  useEffect(() => {
    const ticket = ++request.current
    let active = true
    setStatus(null)
    setMessage(null)
    if (stale) {
      setBusy(false)
      return () => {
        active = false
      }
    }
    setBusy(true)
    void rpc.daemon.plugin
      .archiveRules({ identity: plugin.identity })
      .then((next) => {
        if (active && request.current === ticket) {
          setStatus(next)
          setBusy(false)
        }
      })
      .catch(() => {
        if (active && request.current === ticket) {
          setMessage('error')
          setBusy(false)
        }
      })
    return () => {
      active = false
    }
  }, [plugin.identity, plugin.enabled, stale])

  const refresh = async () => {
    if (busy || !plugin.enabled) return
    const ticket = ++request.current
    setBusy(true)
    setMessage(null)
    try {
      const next = await rpc.daemon.plugin.archiveRules({ identity: plugin.identity, refresh: true })
      if (request.current === ticket) {
        setStatus(next)
        setMessage('success')
      }
    } catch {
      if (request.current === ticket) setMessage('error')
    } finally {
      if (request.current === ticket) setBusy(false)
    }
  }

  return (
    <>
      <PanelSectionTitle>{t('pluginArchiveRulesTitle')}</PanelSectionTitle>
      {status ? (
        <>
          <InfoRow label={t('pluginArchiveRulesSequence')}>{status.sequence}</InfoRow>
          <InfoRow label={t('pluginArchiveRulesCount')}>{status.ruleCount}</InfoRow>
          {status.lastCheckedAt !== null ? <InfoRow label={t('pluginArchiveRulesLastChecked')}>{new Date(status.lastCheckedAt).toLocaleString()}</InfoRow> : null}
          {status.lastUpdatedAt !== null ? <InfoRow label={t('pluginArchiveRulesLastUpdated')}>{new Date(status.lastUpdatedAt).toLocaleString()}</InfoRow> : null}
          {status.lastError ? <InfoRow label={t('pluginArchiveRulesError')}>{status.lastError}</InfoRow> : null}
          <InfoRow label={t('pluginArchiveRulesUpdateUrl')}>{status.updateUrl ?? t('pluginArchiveRulesNone')}</InfoRow>
          <InfoRow label={t('pluginArchiveRulesAutomatic')}>{t(status.automaticUpdates ? 'pluginArchiveRulesEnabled' : 'pluginArchiveRulesDisabled')}</InfoRow>
          <InfoRow label={t('pluginArchiveRulesPublicKey')}>
            <div className="flex min-w-0 items-start gap-2">
              <code className="min-w-0 break-all">{status.publicKey}</code>
              <Button
                variant="outline"
                onClick={() =>
                  void navigator.clipboard
                    .writeText(status.publicKey)
                    .then(() => toast.success(t('pluginArchiveRulesCopied')))
                    .catch(() => toast.error(t('pluginArchiveRulesCopyFailed')))
                }
              >
                {t('pluginArchiveRulesCopy')}
              </Button>
            </div>
          </InfoRow>
        </>
      ) : busy ? (
        <div className="text-xs text-muted-foreground">{t('pluginArchiveRulesRefreshing')}</div>
      ) : null}
      <div className="flex items-center gap-2 pt-1">
        <Button variant="outline" disabled={!plugin.enabled || busy || stale} onClick={() => void refresh()}>
          {busy ? t('pluginArchiveRulesRefreshing') : t('pluginArchiveRulesRefresh')}
        </Button>
        {message === 'success' ? <span className="text-xs text-muted-foreground">{t('pluginArchiveRulesRefreshSuccess')}</span> : null}
        {message === 'error' ? <span className="text-xs text-destructive">{t('pluginArchiveRulesRefreshError')}</span> : null}
      </div>
    </>
  )
}

/** `plugin` 仅已安装插件提供（归档规则与云同步开关）；`hideAccess` = 授权区已完整展示权限 / 网站 / 脚本。 */
export function PluginOverview({
  detail,
  plugin,
  stale,
  hideAccess = false,
}: {
  detail: PluginDetail
  plugin?: PluginDto
  stale: boolean
  hideAccess?: boolean
}) {
  const t = useT()
  return (
    <div className="flex w-full flex-col gap-2">
      {detail.description ? <div className="whitespace-pre-wrap break-words text-sm text-foreground">{detail.description}</div> : null}
      {hideAccess ? null : (
        <>
          <PanelSectionTitle>{t('pluginDetailPermissions')}</PanelSectionTitle>
          {detail.permissions.length === 0 ? (
            <div className="text-xs text-muted-foreground">{t('pluginRiskTooltipStandard')}</div>
          ) : (
            <PermissionRows permissions={detail.permissions} />
          )}
          <PanelSectionTitle>{t('pluginConsentNetworkHosts')}</PanelSectionTitle>
          <HostChips hosts={detail.networkHosts} />
          {detail.pageScripts.length > 0 ? (
            <>
              <PanelSectionTitle>{t('pluginConsentPageScripts')}</PanelSectionTitle>
              <PageScripts scripts={detail.pageScripts} />
            </>
          ) : null}
        </>
      )}
      {plugin?.contributions.archiveRules ? <ArchiveRules plugin={plugin} stale={stale} /> : null}
      {plugin ? <PluginSyncToggles plugin={plugin} /> : null}
      <PanelSectionTitle>{t('pluginDetailInfo')}</PanelSectionTitle>
      <InfoRow label={t('pluginDetailIdentity')}>{detail.identity}</InfoRow>
      {detail.author ? <InfoRow label={t('pluginDetailAuthor')}>{detail.author}</InfoRow> : null}
      {detail.homepage ? (
        <InfoRow label={t('pluginDetailHomepage')}>
          <div className="flex min-w-0">
            <ExtLink href={detail.homepage} className="text-sm" />
          </div>
        </InfoRow>
      ) : null}
      {detail.publishTime ? <InfoRow label={t('pluginDetailPublishTime')}>{detail.publishTime}</InfoRow> : null}
      {detail.minAppVersion ? <InfoRow label={t('pluginDetailMinAppVersion')}>{detail.minAppVersion}</InfoRow> : null}
      {detail.settingsCount > 0 ? (
        <InfoRow label={t('pluginDetailSettings')}>{t('pluginDetailSettingsCount', { count: detail.settingsCount })}</InfoRow>
      ) : null}
      {detail.tags.length > 0 ? (
        <div className="flex flex-wrap gap-1">
          {detail.tags.map((tag) => (
            <Badge key={tag}>{tag}</Badge>
          ))}
        </div>
      ) : null}
      <PanelSectionTitle>{t('pluginDetailUsage')}</PanelSectionTitle>
      <div className="text-xs text-muted-foreground">{t('pluginDetailUsageBody')}</div>
    </div>
  )
}
