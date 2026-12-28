// 插件界面宿主：按视图声明选 NSH 应用（`nsh`）、可移植视图（`portable`）或 GPUI Shell 兼容层（`desktop`），
// 三者都在 sandbox iframe 里运行。可移植视图挂载即 `view.open`、卸载即 `view.close`。

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useI18n } from '../../../i18n'
import { cn } from '../../../lib/cn'
import { NAV_BUILTIN_TARGETS } from '../../../lib/rpc'
import type { PluginDto, PluginViewDeclDto } from '../../../lib/rpc'
import { useFileSizeUnits } from '../../../lib/useFileSizeUnits'
import { fetchPluginImage } from '../../../lib/rpc/http'
import { pluginUsable } from '../contributions'
import { pluginCapabilities, loadRuntime, requiredSides } from '../nsh/runtime'
import { loadPluginPackage } from '../nsh/packageCache'
import { Loading, Notice, PluginFrame } from '../nsh/PluginFrame'
import type { FramePlan, PluginFrameProps, PortableBinding } from '../nsh/PluginFrame'
import { usePlugins } from '../usePluginContributions'
import { ViewSession, useViewSession, viewError } from './viewStore'

export interface PluginViewHostProps {
  identity: string
  view: string
  /** 任务详情 tab 传入的任务 id。 */
  taskId?: string
  className?: string
  /** 承载容器的关闭处理（弹窗等）；插件 `ctx.close()` 时调用。不传表示无可关闭容器。 */
  onClose?: () => void
}

type FrameProps = Omit<PluginFrameProps, 'load' | 'portable'>

/** data URL 才能进 iframe：父页的 blob 地址对不透明源不可读。 */
async function imageDataUrl(session: string, id: string, signal: AbortSignal): Promise<string> {
  const bytes = new Uint8Array(await (await fetchPluginImage(session, id, signal)).arrayBuffer())
  let binary = ''
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  return `data:image/png;base64,${btoa(binary)}`
}

function PortableView({ session, frameProps }: { session: ViewSession; frameProps: FrameProps }) {
  const { t } = useI18n()
  const state = useViewSession(session)
  const images = useRef<AbortController | null>(null)
  useEffect(() => {
    const controller = new AbortController()
    images.current = controller
    return () => controller.abort()
  }, [])
  const load = useCallback(async (): Promise<FramePlan> => {
    const runtime = await loadRuntime()
    // 打包时的能力声明含 `clipboard`；可移植视图不读剪贴板，写入走 `fluxdown.copy`。
    const capabilities = JSON.parse(runtime.apps.portable.capabilities) as object
    const app = { ...runtime.apps.portable, capabilities: JSON.stringify({ ...capabilities, clipboard: false }) }
    return { runtime, app, mode: 'portable', privileged: false, networkHosts: [] }
  }, [])

  const error = viewError(state.tree)
  const banner = error === null ? null : t('pluginViewError', { message: error })
  const fileSizeUnits = useFileSizeUnits()
  // 帧号只跟树走：渲染端按它判断插件是否回应了输入。
  const shown = useRef<{ tree: typeof state.tree; revision: number }>({ tree: null, revision: 0 })
  const binding = useMemo((): PortableBinding | null => {
    if (state.tree === null) return null
    if (shown.current.tree !== state.tree) shown.current = { tree: state.tree, revision: shown.current.revision + 1 }
    return {
      frame: { revision: shown.current.revision, tree: state.tree, banner, fileSizeUnits },
      event: (node, event) => session.send(node, event as Parameters<ViewSession['send']>[1]),
      image: async (id) => {
        const current = session.sessionId
        if (current === null || images.current === null) throw new Error('plugin view session is closed')
        return imageDataUrl(current, id, images.current.signal)
      },
    }
  }, [state.tree, banner, fileSizeUnits, session])

  const reopen = { label: t('pluginViewReopen'), run: () => void session.open() }
  if (state.phase === 'failed') return <Notice text={t('pluginViewError', { message: state.error ?? '' })} action={reopen} />
  if (state.phase === 'closed') return <Notice text={t('pluginViewClosed')} action={reopen} />
  if (binding === null) return <Loading />
  return <PluginFrame {...frameProps} load={load} portable={binding} />
}

function PortableHost({ identity, view, taskId, onClose, frameProps }: PluginViewHostProps & { frameProps: FrameProps }) {
  const { locale } = useI18n()
  const [session, setSession] = useState<ViewSession | null>(null)
  // The open request captures the initial locale; later changes update that session in place.
  const localeRef = useRef(locale)
  const onCloseRef = useRef(onClose)
  useEffect(() => {
    localeRef.current = locale
    onCloseRef.current = onClose
  })
  const closable = onClose !== undefined

  useEffect(() => {
    const next = new ViewSession({ identity, view, taskId, locale: localeRef.current })
    if (closable) next.onRequestClose = () => onCloseRef.current?.()
    setSession(next)
    void next.open()
    return () => next.dispose()
  }, [identity, view, taskId, closable])
  useEffect(() => {
    session?.setLocale(locale)
  }, [locale, session])

  return session ? <PortableView session={session} frameProps={frameProps} /> : null
}

/** `app` / `gpui`：包内容经 RPC 取得，插件版本变化时整个重建。 */
function PackageHost({ plugin, decl, frameProps }: { plugin: PluginDto; decl: PluginViewDeclDto; frameProps: FrameProps }) {
  const { t } = useI18n()
  const { identity, packageRevision } = plugin
  const viewId = decl.id
  const load = useCallback(async (): Promise<FramePlan> => {
    const [runtime, files] = await Promise.all([loadRuntime(), loadPluginPackage(identity, viewId, packageRevision)])
    const capabilities = pluginCapabilities(files.networkHosts, files.privileged)
    const sides = requiredSides(
      files.files.filter((file) => file.encoding === 'utf8' && /\.m?js$/.test(file.path)).map((file) => file.data),
      runtime.imports,
    )
    const app =
      files.mode === 'gpui'
        ? { ...runtime.apps.gpui, capabilities, entrySides: [...new Set([...runtime.apps.gpui.entrySides, ...sides])] }
        : {
            appId: identity,
            capabilities,
            linked: false,
            nativeExports: {},
            chunks: {},
            assets: {},
            entrySides: sides,
            fonts: [],
            chunkFonts: {},
            chunkSides: {},
          }
    return {
      runtime,
      app,
      package: { entry: files.entry, files: files.files },
      mode: files.mode,
      privileged: files.privileged,
      networkHosts: files.networkHosts,
    }
  }, [identity, viewId, packageRevision])

  if (!pluginUsable(plugin)) return <Notice text={t('pluginViewClosed')} />
  return <PluginFrame key={packageRevision ?? 0} {...frameProps} load={load} />
}

export function PluginViewHost(props: PluginViewHostProps) {
  const { identity, view, taskId, className, onClose } = props
  const { t } = useI18n()
  const plugins = usePlugins()
  const plugin = plugins.find((item) => item.identity === identity)
  const decl = plugin?.contributions.views.find((item) => item.id === view)
  const routes = useMemo(
    () => [...NAV_BUILTIN_TARGETS, ...(plugin?.contributions.views.filter((item) => item.location === 'activity').map((item) => `view:${item.id}`) ?? [])],
    [plugin],
  )

  let body
  if (!plugin || !decl) body = plugins.length === 0 ? <Loading /> : <Notice text={t('pluginViewClosed')} />
  else {
    const frameProps: FrameProps = {
      identity,
      view,
      taskId: taskId ?? null,
      title: decl.title,
      routes,
      height: (decl.nsh ?? decl.desktop)?.height,
      onClose,
    }
    body =
      !decl.nsh && decl.portable ? (
        <PortableHost {...props} frameProps={frameProps} />
      ) : (
        <PackageHost plugin={plugin} decl={decl} frameProps={frameProps} />
      )
  }

  return <div className={cn('flex min-h-0 min-w-0 flex-col', onClose === undefined && 'h-full', className)}>{body}</div>
}
