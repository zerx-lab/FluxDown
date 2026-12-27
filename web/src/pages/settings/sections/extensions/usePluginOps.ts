// 已安装插件的操作与安装流程（启停 / 重载 / 卸载 / zip 上传 / 服务端开发目录 / 安装后授权），
// 状态放在插件页根组件，切换子页不丢。

import { useRef, useState } from 'react'
import { useT } from '../../../../i18n'
import { METHOD, call, rpc, uploadBlob } from '../../../../lib/rpc'
import type { InstalledPlugin, PluginDto } from '../../../../lib/rpc'
import { confirmDialog, toast } from '../../../../ui'
import { extensionErrorText, pluginFailureText } from './errors'
import { conflictNotice, postInstallConsent } from './logic'
import type { ConsentSet } from './logic'

/** 安装（解包 / 校验 / 加载）可能比默认 30s 更久。 */
const INSTALL_TIMEOUT_MS = 180_000

export type ZipPhase = { kind: 'uploading'; fraction: number } | { kind: 'installing' } | null

export interface PluginOps {
  devMode: boolean
  setDevMode: (on: boolean) => void
  /** 服务端开发目录输入。 */
  devDir: string
  setDevDir: (value: string) => void
  installingDir: boolean
  installDir: () => Promise<void>
  zipPhase: ZipPhase
  installZip: (file: File) => Promise<void>
  installError: string | undefined
  dismissInstallError: () => void
  reloadErrors: Partial<Record<string, string>>
  clearReloadError: (identity: string) => void
  busy: ReadonlySet<string>
  setEnabled: (plugin: PluginDto, enabled: boolean) => Promise<void>
  uninstall: (plugin: PluginDto) => Promise<void>
  reload: (plugin: PluginDto) => Promise<void>
  onInstalled: (result: InstalledPlugin, confirmed?: ConsentSet | null, updating?: boolean) => Promise<void>
  onInstallFailed: (error: unknown) => void
  /** 安装 / 重载后发现缺失的组件线名。 */
  missing: string[] | null
  dismissMissing: () => void
}

export function usePluginOps(plugins: readonly PluginDto[], openConsent: (identity: string) => void): PluginOps {
  const t = useT()
  const [devMode, setDevMode] = useState(false)
  const [devDir, setDevDir] = useState('')
  const [installError, setInstallError] = useState<string>()
  const [reloadErrors, setReloadErrors] = useState<Partial<Record<string, string>>>({})
  const [installingDir, setInstallingDir] = useState(false)
  const [zipPhase, setZipPhase] = useState<ZipPhase>(null)
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set())
  const [missing, setMissing] = useState<string[] | null>(null)
  const pluginsRef = useRef(plugins)
  pluginsRef.current = plugins

  /** 操作发起时已安装的插件 identity（引擎在应答前就广播新插件表，应答后再看快照已分不出是安装还是更新）。 */
  const installedIdentities = (): ReadonlySet<string> => new Set(pluginsRef.current.map((item) => item.identity))

  const clearReloadError = (identity: string) => {
    setReloadErrors((current) => {
      if (!Object.hasOwn(current, identity)) return current
      const next = { ...current }
      delete next[identity]
      return next
    })
  }

  const showResolverConflicts = async (latest: PluginDto[], identity: string) => {
    // 提示需对照最新站点默认；读取失败按「无记录」处理（宁可多提示）。
    const defaults = await rpc.daemon.plugin.siteDefaults().catch(() => [])
    const message = conflictNotice(latest, defaults, identity, t)
    if (message !== null) toast.warning(`${t('pluginResolverConflictsHeading')}\n\n${message}`)
  }

  const readPluginsForConflictCheck = async () => {
    try {
      return await rpc.daemon.plugin.list()
    } catch (error) {
      toast.error(t('pluginResolverUrlConflictsCheckFailed', { message: extensionErrorText(t, error) }))
      return null
    }
  }

  /**
   * 安装 / 更新成功后的统一授权流程：待授权集合与用户安装前确认的集合吻合 → 直接授权，否则打开授权面板。
   * `confirmed` 仅市场路径提供；`updating` = 操作发起时该插件已安装（提示文案用「已更新」）。
   */
  const onInstalled = async (result: InstalledPlugin, confirmed: ConsentSet | null = null, updating = false) => {
    setInstallError(undefined)
    clearReloadError(result.identity)
    toast.success(t(updating ? 'pluginOpUpdateSuccess' : 'pluginOpInstallSuccess'))
    if (result.missingComponents?.length) setMissing(result.missingComponents)
    let latest = await readPluginsForConflictCheck()
    if (latest === null) return
    const plugin = latest.find((item) => item.identity === result.identity)
    if (plugin === undefined) return
    const action = postInstallConsent(plugin, confirmed)
    if (action === 'dialog') {
      openConsent(plugin.identity)
    } else if (action === 'grant') {
      try {
        await rpc.daemon.plugin.consent({ identity: plugin.identity, permissions: plugin.permissions, networkHosts: plugin.networkHosts })
        // Market pre-approval can turn a potential overlap into an active one.
        latest = await readPluginsForConflictCheck()
      } catch (error) {
        toast.error(t('pluginConsentFailed', { message: extensionErrorText(t, error) }))
        openConsent(plugin.identity)
      }
    }
    if (latest !== null) await showResolverConflicts(latest, result.identity)
  }
  const onInstallFailed = (error: unknown) => {
    setInstallError(t('pluginOpInstallFailed', { message: pluginFailureText(t, error) }))
    toast.error(t('pluginOpInstallFailed', { message: extensionErrorText(t, error) }))
  }

  const withBusy = async (identity: string, action: () => Promise<void>) => {
    if (busy.has(identity)) return
    setBusy((current) => new Set(current).add(identity))
    try {
      await action()
    } finally {
      setBusy((current) => {
        const next = new Set(current)
        next.delete(identity)
        return next
      })
    }
  }

  const setEnabled = (plugin: PluginDto, enabled: boolean) =>
    withBusy(plugin.identity, async () => {
      try {
        await rpc.daemon.plugin.setEnabled({ identity: plugin.identity, enabled })
      } catch (error) {
        toast.error(t('pluginOpEnabledFailed', { message: extensionErrorText(t, error) }))
        return
      }
      if (enabled) {
        const latest = await readPluginsForConflictCheck()
        if (latest !== null) await showResolverConflicts(latest, plugin.identity)
      }
    })

  const uninstall = async (plugin: PluginDto) => {
    const ok = await confirmDialog({
      title: t('pluginUninstallTitle'),
      description: t('pluginUninstallMsg', { name: plugin.name }),
      okLabel: t('pluginUninstallTooltip'),
      intent: 'destructive',
    })
    if (!ok) return
    await withBusy(plugin.identity, async () => {
      try {
        await rpc.daemon.plugin.uninstall({ identity: plugin.identity })
        clearReloadError(plugin.identity)
        toast.success(t('pluginOpUninstallSuccess'))
      } catch (error) {
        toast.error(t('pluginOpUninstallFailed', { message: extensionErrorText(t, error) }))
      }
    })
  }

  const reload = (plugin: PluginDto) =>
    withBusy(plugin.identity, async () => {
      clearReloadError(plugin.identity)
      try {
        const result = await rpc.daemon.plugin.reloadDev({ identity: plugin.identity })
        toast.success(t('pluginOpReloadSuccess'))
        if (result.missingComponents?.length) setMissing(result.missingComponents)
      } catch (error) {
        setReloadErrors((current) => ({
          ...current,
          [plugin.identity]: t('pluginOpReloadFailed', { message: pluginFailureText(t, error) }),
        }))
        toast.error(t('pluginOpReloadFailed', { message: extensionErrorText(t, error) }))
      }
    })

  /** 浏览器选 zip → 上传 blob → `daemon.plugin.install {blobId}`。 */
  const installZip = async (file: File) => {
    if (zipPhase) return
    setInstallError(undefined)
    setZipPhase({ kind: 'uploading', fraction: 0 })
    const installedBefore = installedIdentities()
    try {
      const blobId = await uploadBlob('plugins', file, {
        onProgress: (fraction) => setZipPhase({ kind: 'uploading', fraction }),
      })
      setZipPhase({ kind: 'installing' })
      const result = await call<InstalledPlugin>(METHOD.DAEMON_PLUGIN_INSTALL, { blobId }, { timeoutMs: INSTALL_TIMEOUT_MS })
      await onInstalled(result, null, installedBefore.has(result.identity))
    } catch (error) {
      onInstallFailed(error)
    } finally {
      setZipPhase(null)
    }
  }

  const installDir = async () => {
    const dirPath = devDir.trim()
    if (dirPath === '' || installingDir) return
    setInstallError(undefined)
    setInstallingDir(true)
    const installedBefore = installedIdentities()
    try {
      const result = await rpc.daemon.plugin.installDev({ dirPath })
      await onInstalled(result, null, installedBefore.has(result.identity))
      setDevDir('')
    } catch (error) {
      onInstallFailed(error)
    } finally {
      setInstallingDir(false)
    }
  }

  return {
    devMode,
    setDevMode,
    devDir,
    setDevDir,
    installingDir,
    installDir,
    zipPhase,
    installZip,
    installError,
    dismissInstallError: () => setInstallError(undefined),
    reloadErrors,
    clearReloadError,
    busy,
    setEnabled,
    uninstall,
    reload,
    onInstalled,
    onInstallFailed,
    missing,
    dismissMissing: () => setMissing(null),
  }
}
