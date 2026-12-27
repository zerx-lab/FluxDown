// 市场安装共用流程：权限确认（详情面板里的授权区）→ 安装调用 → 安装后授权（onInstalled）。
// 公开市场（`daemon.plugin.marketInstall`）与专属插件（`agent.privatePlugin.install`）只在安装调用与
// 「版本已变」时刷新哪个目录上不同；确认文案与权限差集规则（`permissionsToConfirm` / `hostsToConfirm`）同一份。

import { useState } from 'react'
import { useI18n } from '../../../../i18n'
import { RpcError, rpc } from '../../../../lib/rpc'
import type { InstalledPlugin, MarketEntryDto, PluginDto } from '../../../../lib/rpc'
import { hostsToConfirm, isPrivateEntry, localizedMarketEntry, permissionsToConfirm, replacesLocalPlugin, riskOf } from './logic'
import type { ConsentSet } from './logic'
import type { ConsentView } from './PluginConsent'

export interface MarketInstallOptions {
  onInstalled: (result: InstalledPlugin, confirmed: ConsentSet | null, updating: boolean) => void | Promise<void>
  onInstallFailed: (error: unknown) => void
  /** 用户确认的版本已不是最新（`marketVersionChanged`）：刷新对应目录，让下一次点击按新版本重新确认。 */
  reloadCatalog: (entry: MarketEntryDto) => Promise<void>
}

/** 等待用户决定的安装前确认。 */
export interface MarketConfirm {
  entry: MarketEntryDto
  view: ConsentView
  answer: (ok: boolean) => void
}

export interface MarketInstall {
  /** 安装中的插件 id。 */
  pending: ReadonlySet<string>
  install: (entry: MarketEntryDto, installed: PluginDto | undefined) => Promise<void>
  confirm: MarketConfirm | null
}

export function useMarketInstall({ onInstalled, onInstallFailed, reloadCatalog }: MarketInstallOptions): MarketInstall {
  const { t, locale } = useI18n()
  const [pending, setPending] = useState<ReadonlySet<string>>(new Set())
  const [confirm, setConfirm] = useState<MarketConfirm | null>(null)

  const install = async (entry: MarketEntryDto, installed: PluginDto | undefined) => {
    const pluginId = entry.pluginId
    if (pending.has(pluginId)) return
    const permissions = permissionsToConfirm(entry, installed)
    const networkHosts = hostsToConfirm(entry, installed)
    const confirmed: ConsentSet = { permissions, networkHosts }
    // 私有安装将替换本机同 id 的非私有插件时，即使没有新增权限也要弹确认（带替换警示）。
    const replaces = replacesLocalPlugin(entry, installed)
    if (permissions.length > 0 || networkHosts.length > 0 || replaces) {
      const updating = installed !== undefined
      const name = localizedMarketEntry(entry, locale).name || pluginId
      const ok = await new Promise<boolean>((resolve) => {
        setConfirm({
          entry,
          answer: (answer) => {
            setConfirm(null)
            resolve(answer)
          },
          view: {
            title: t(updating ? 'pluginPermConfirmUpdateTitle' : 'pluginPermConfirmInstallTitle', { name }),
            intro:
              t(updating ? 'pluginPermConfirmUpdateBody' : 'pluginPermConfirmInstallBody', { version: entry.version }) +
              (replaces ? `\n\n${t('privatePluginReplaceWarning')}` : ''),
            permissions,
            networkHosts,
            risk: riskOf(entry.permissions),
            okLabel: t(updating ? 'pluginPermConfirmUpdateOk' : 'pluginPermConfirmInstallOk'),
          },
        })
      })
      if (!ok) return
    }
    setPending((current) => new Set(current).add(pluginId))
    try {
      // `entry.version` 即用户确认权限时看到的版本。
      const target = { pluginId, version: entry.version }
      const result = isPrivateEntry(entry) ? await rpc.agent.privatePlugin.install(target) : await rpc.daemon.plugin.marketInstall(target)
      await onInstalled(result, confirmed, installed !== undefined)
    } catch (error) {
      if (error instanceof RpcError && error.reason === 'marketVersionChanged') await reloadCatalog(entry)
      onInstallFailed(error)
    } finally {
      setPending((current) => {
        const next = new Set(current)
        next.delete(pluginId)
        return next
      })
    }
  }

  return { pending, install, confirm }
}
