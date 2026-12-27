// 受管组件（ffmpeg / yt-dlp）与镜像地址的状态：生效状态、手动路径、托管安装（版本列表 / 安装 /
// 卸载 / 下载进度）。放在插件页根组件，切换子页不丢进度与输入。

import { useCallback, useEffect, useRef, useState } from 'react'
import type { RefObject } from 'react'
import { useT } from '../../../../i18n'
import { METHOD, RpcError, call, rpc, rpcStore, useConfigValue, useDaemon, useServiceEvents } from '../../../../lib/rpc'
import type { ComponentKind, ComponentStatus, ComponentStatusDto, EventFrame } from '../../../../lib/rpc'
import { confirmDialog, toast } from '../../../../ui'
import { extensionErrorText } from './errors'

/** 手动指定可执行文件路径的 daemon 配置键（与引擎 `CONFIG_*_PATH` 一致）。 */
const MANUAL_PATH_KEYS: Record<ComponentKind, string> = {
  ffmpeg: 'component.ffmpeg.path',
  ytdlp: 'component.ytdlp.path',
}

export const COMPONENT_TITLE_KEYS: Record<ComponentKind, string> = { ffmpeg: 'componentsFfmpegTitle', ytdlp: 'componentsYtdlpTitle' }

const MIRROR_KEY = 'component_mirror_base'

/** 安装是长耗时 RPC（下载 + 解压），进度走引擎事件；超时放宽到 30 分钟。 */
const INSTALL_TIMEOUT_MS = 30 * 60_000
const MAX_CONFLICT_RETRIES = 3

const EMPTY_COMPONENTS: ComponentStatusDto[] = []
const selectComponents = (daemon: { components: ComponentStatusDto[] }) => daemon.components

/** `daemon.config.patch` 乐观并发：冲突时用服务端回带的最新 revision 重试。 */
async function patchConfigValue(key: string, value: string): Promise<void> {
  let revision = rpcStore.peek().snapshot?.daemon.config.revision ?? 0
  for (let attempt = 0; ; attempt += 1) {
    try {
      await rpc.daemon.config.patch({ expectedRevision: revision, values: { [key]: value } })
      return
    } catch (error) {
      if (attempt < MAX_CONFLICT_RETRIES && error instanceof RpcError && error.is('conflict') && error.revision !== undefined) {
        revision = error.revision
        continue
      }
      throw error
    }
  }
}

/** 组件的三种来源（`ComponentStatus.source`；`none` 不在其中）。 */
export type SourceView = 'manual' | 'managed' | 'system'

interface InstallProgress {
  installing: boolean
  downloaded: number
  total: number
}

export interface ComponentController {
  kind: ComponentKind
  title: string
  status: ComponentStatus | undefined
  view: SourceView | null
  setView: (view: SourceView) => void
  configPath: string
  pathValue: string
  setPathValue: (value: string) => void
  pathInput: RefObject<HTMLInputElement | null>
  syncFromConfig: () => void
  savingPath: boolean
  savePath: (raw: string) => Promise<void>
  versions: readonly string[]
  versionsLoading: boolean
  versionsError: string | null
  selected: string | null
  setSelected: (version: string) => void
  fetchVersions: () => Promise<void>
  progress: InstallProgress
  uninstalling: boolean
  install: () => Promise<void>
  uninstall: () => Promise<void>
}

/** `active`：组件子页可见；版本列表只在可见后懒拉。 */
export function useComponent(kind: ComponentKind, stale: boolean, active: boolean): ComponentController {
  const t = useT()
  const title = t(COMPONENT_TITLE_KEYS[kind])
  const components = useDaemon(selectComponents, EMPTY_COMPONENTS)
  const snapshotStatus = components.find((entry) => entry.component === kind)
  // `daemon.component.get` 回流：仅在快照里的该条目仍是当时那个对象时覆盖，快照一更新即让位。
  const [override, setOverride] = useState<{ base: ComponentStatusDto | undefined; status: ComponentStatusDto } | null>(null)
  const dto = override && override.base === snapshotStatus ? override.status : snapshotStatus
  const status: ComponentStatus | undefined = dto?.status
  /** 用户点选的来源列；未点选时跟随正在使用的来源。 */
  const [view, setView] = useState<SourceView | null>(null)

  // ── 手动路径 ──
  const configPath = useConfigValue(MANUAL_PATH_KEYS[kind])?.trim() ?? ''
  const [pathValue, setPathValue] = useState(configPath)
  const pathSynced = useRef(configPath)
  const pathInput = useRef<HTMLInputElement>(null)
  const [savingPath, setSavingPath] = useState(false)

  // 配置变更且输入框未聚焦时才覆盖用户输入；聚焦期间的变更在失焦后补同步。
  const syncFromConfig = useCallback(() => {
    if (pathSynced.current === configPath) return
    if (pathInput.current !== null && document.activeElement === pathInput.current) return
    pathSynced.current = configPath
    setPathValue(configPath)
  }, [configPath])
  useEffect(syncFromConfig, [syncFromConfig])

  const savePath = async (raw: string) => {
    const path = raw.trim()
    if (savingPath || path === configPath) return
    setSavingPath(true)
    pathSynced.current = path
    try {
      await patchConfigValue(MANUAL_PATH_KEYS[kind], path)
      // 重新探测生效状态（快照的 componentsChanged 事件也会随后到达）。
      const base = snapshotStatus
      void rpc.daemon.component
        .get({ component: kind })
        .then((status) => setOverride({ base, status }))
        .catch(() => undefined)
    } catch (error) {
      toast.error(extensionErrorText(t, error))
    } finally {
      setSavingPath(false)
    }
  }

  // ── 版本列表 ──
  const [versions, setVersions] = useState<string[]>([])
  const [versionsLoading, setVersionsLoading] = useState(false)
  const [versionsError, setVersionsError] = useState<string | null>(null)
  const [versionsRequested, setVersionsRequested] = useState(false)
  const [selected, setSelected] = useState<string | null>(null)

  const fetchVersions = async () => {
    if (versionsLoading) return
    setVersionsRequested(true)
    setVersionsLoading(true)
    setVersionsError(null)
    try {
      const result = await rpc.daemon.component.listVersions({ component: kind })
      setVersions(result.versions)
      setSelected((current) => {
        if (current !== null && result.versions.includes(current)) return current
        return result.latestStable === '' ? (result.versions[0] ?? null) : result.latestStable
      })
    } catch (error) {
      setVersionsError(extensionErrorText(t, error))
    } finally {
      setVersionsLoading(false)
    }
  }

  const canFetch = status?.managedSupported === true
  const fetchVersionsRef = useRef(fetchVersions)
  fetchVersionsRef.current = fetchVersions
  // 版本列表只在「子页可见、受支持且连接就绪」首次成立时懒拉一次，之后靠刷新按钮。
  useEffect(() => {
    if (active && canFetch && !versionsRequested && !stale) void fetchVersionsRef.current()
  }, [active, canFetch, versionsRequested, stale])

  // ── 安装 / 卸载 / 进度 ──
  const [progress, setProgress] = useState<InstallProgress>({ installing: false, downloaded: 0, total: 0 })
  const [uninstalling, setUninstalling] = useState(false)
  const installPending = useRef(false)
  const lastResult = useRef<{ ok: boolean; message: string } | null>(null)

  const onEvent = useCallback(
    (frame: EventFrame) => {
      const outer = frame.event
      if (outer.service !== 'agent' || outer.event.type !== 'daemon' || outer.event.data.type !== 'engine') return
      const message = outer.event.data.data
      if (message.type === 'componentProgress' && message.component === kind) {
        setProgress({ installing: true, downloaded: message.downloadedBytes, total: message.totalBytes })
      } else if (message.type === 'componentResult' && message.component === kind) {
        lastResult.current = { ok: message.ok, message: message.message }
        // 非本页发起的安装（如另一个客户端）：结果到达即结束进度展示。
        if (!installPending.current) setProgress((current) => ({ ...current, installing: false }))
      }
    },
    [kind],
  )
  useServiceEvents(onEvent)

  const install = async () => {
    if (installPending.current || uninstalling) return
    installPending.current = true
    lastResult.current = null
    setProgress({ installing: true, downloaded: 0, total: 0 })
    try {
      await call(METHOD.DAEMON_COMPONENT_INSTALL, { component: kind, version: selected ? selected : null }, { timeoutMs: INSTALL_TIMEOUT_MS })
      toast.success(t('componentsInstallSuccess', { name: title }))
    } catch (error) {
      // 引擎推送的结果携带真实错误说明；RPC 错误只有错误码。
      const pushed = lastResult.current as { ok: boolean; message: string } | null // 事件回调在 await 期间写入，TS 看不到
      const detail = pushed && !pushed.ok && pushed.message !== '' ? pushed.message : extensionErrorText(t, error)
      toast.error(t('componentsInstallFailed', { message: detail }))
    } finally {
      installPending.current = false
      setProgress((current) => ({ ...current, installing: false }))
    }
  }

  const uninstall = async () => {
    const ok = await confirmDialog({
      title: t('componentsUninstallConfirmTitle', { name: title }),
      description: t('componentsUninstallConfirmMsg', { name: title }),
      okLabel: t('componentsUninstallButton'),
      intent: 'destructive',
    })
    if (!ok || uninstalling || installPending.current) return
    setUninstalling(true)
    try {
      await rpc.daemon.component.uninstall({ component: kind })
      toast.success(t('componentsUninstallSuccess', { name: title }))
    } catch (error) {
      toast.error(t('componentsUninstallFailed', { message: extensionErrorText(t, error) }))
    } finally {
      setUninstalling(false)
    }
  }

  return {
    kind,
    title,
    status,
    view,
    setView,
    configPath,
    pathValue,
    setPathValue,
    pathInput,
    syncFromConfig,
    savingPath,
    savePath,
    versions,
    versionsLoading,
    versionsError,
    selected,
    setSelected,
    fetchVersions,
    progress,
    uninstalling,
    install,
    uninstall,
  }
}

export interface ComponentMirror {
  value: string
  setValue: (value: string) => void
  saving: boolean
  busy: boolean
  save: () => Promise<void>
}

/** 组件下载镜像地址。 */
export function useComponentMirror(stale: boolean): ComponentMirror {
  const t = useT()
  const configured = useConfigValue(MIRROR_KEY) ?? ''
  const [draft, setDraft] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const value = draft ?? configured
  const busy = stale || saving

  const save = async () => {
    if (busy || value.trim() === configured) return
    setSaving(true)
    try {
      await patchConfigValue(MIRROR_KEY, value.trim())
      setDraft(null)
    } catch (error) {
      toast.error(extensionErrorText(t, error))
    } finally {
      setSaving(false)
    }
  }

  return { value, setValue: setDraft, saving, busy, save }
}
