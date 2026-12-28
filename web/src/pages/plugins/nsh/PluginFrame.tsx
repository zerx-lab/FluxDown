// 一个插件界面的 sandbox iframe：准备启动参数、握手、转发契约调用与事件；起不来或崩溃时可重试。

import { useEffect, useMemo, useRef, useState } from 'react'
import { useI18n } from '../../../i18n'
import { cn } from '../../../lib/cn'
import { copyText } from '../../../lib/copy'
import { RpcError, call, errorMessage, rpc } from '../../../lib/rpc'
import { useTheme } from '../../../theme'
import { Button, Spinner, toast } from '../../../ui'
import { pluginNavigate } from '../view/viewStore'
import { recordPluginAudit } from './audit'
import { handleCall, handlePost } from './bridge'
import type { BridgeHost } from './bridge'
import { createFrameCoalescer, openFrameChannel } from './channel'
import type { FrameChannel } from './channel'
import type { AppConfig, FrameBoot, FromFrame } from './frameProtocol'
import { openPluginStorage } from './pluginStorage'
import type { PluginStorage } from './pluginStorage'
import { frameDocument } from './runtime'
import type { LoadedRuntime } from './runtime'
import { themeSnapshot } from './theme'
import type { PluginParams, PortableFrame } from '../../../../../packages/plugin-ui/src/protocol'

/** 只等 iframe 脚本本身；运行时下载与应用启动的失败由 iframe 上报。 */
const HANDSHAKE_TIMEOUT_MS = 30_000
/** 插件代码经 `fluxdown.call` 发起的请求超时；安装类 daemon 方法耗时较长。 */
const PLUGIN_CALL_TIMEOUT_MS = 120_000

export interface FramePlan {
  runtime: LoadedRuntime
  app: AppConfig
  package?: FrameBoot['package']
  mode: PluginParams['mode']
  privileged: boolean
  networkHosts: string[]
}

export interface PortableBinding {
  frame: PortableFrame
  event: NonNullable<BridgeHost['portable']>['event']
  image: NonNullable<BridgeHost['portable']>['image']
}

export interface PluginFrameProps {
  identity: string
  view: string
  taskId: string | null
  title: string
  routes: string[]
  /** 弹窗里的高度建议（manifest `height`）。 */
  height?: number
  onClose?: () => void
  /** 每次挂载与重试各调用一次；须保持引用稳定，变化即重建 iframe 内的应用。 */
  load(): Promise<FramePlan>
  portable?: PortableBinding
}

/** 浏览器禁用站点存储时界面照常打开，内容只在本次有效。 */
async function storageOf(identity: string): Promise<PluginStorage> {
  try {
    return await openPluginStorage(identity)
  } catch (failure) {
    console.warn('plugin view storage is kept in memory only', failure)
    return { initial: [], write: () => Promise.resolve() }
  }
}

export function Notice({ text, action }: { text: string; action?: { label: string; run: () => void } }) {
  return (
    <div className="flex flex-col items-center justify-center gap-3 px-6 py-10 text-center text-sm text-muted-foreground">
      <div className="max-w-full whitespace-pre-wrap break-words">{text}</div>
      {action ? (
        <Button variant="outline" onClick={action.run}>
          {action.label}
        </Button>
      ) : null}
    </div>
  )
}

export function Loading() {
  const { t } = useI18n()
  return (
    <div className="flex items-center justify-center gap-2 px-6 py-10 text-sm text-muted-foreground">
      <Spinner size="md" />
      {t('pluginViewLoading')}
    </div>
  )
}

export function PluginFrame(props: PluginFrameProps) {
  const [attempt, setAttempt] = useState(0)
  return <FrameAttempt key={attempt} {...props} onRetry={() => setAttempt((value) => value + 1)} />
}

function FrameAttempt(props: PluginFrameProps & { onRetry(): void }) {
  const { identity, view, taskId, title, height, onClose, onRetry, load, portable } = props
  const { t, locale } = useI18n()
  const { prefs, mode } = useTheme()
  const theme = useMemo(() => themeSnapshot(prefs, mode), [prefs, mode])
  const [frameDoc, setFrameDoc] = useState<{ html: string; privileged: boolean } | null>(null)
  const [mounted, setMounted] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const iframe = useRef<HTMLIFrameElement>(null)
  const channel = useRef<FrameChannel | null>(null)
  const coalescer = useRef<ReturnType<typeof createFrameCoalescer<PortableFrame>> | null>(null)
  // 启动参数与回调取调用时刻的最新值，它们变化不重建 iframe。
  const latest = useRef({ t, locale, theme, routes: props.routes, onClose, portable })
  useEffect(() => {
    latest.current = { t, locale, theme, routes: props.routes, onClose, portable }
  })
  const closable = onClose !== undefined

  useEffect(() => {
    let disposed = false
    let opened: FrameChannel | null = null
    let timeout: number | undefined
    const frames = createFrameCoalescer<PortableFrame>((value) => opened?.send({ type: 'event', name: 'portable.frame', data: value }))
    coalescer.current = frames

    void Promise.all([load(), storageOf(identity)])
      .then(([plan, storage]) => {
        if (disposed) return
        const { theme: initialTheme, locale: initialLocale, routes, portable: binding } = latest.current
        const params: PluginParams = {
          mode: plan.mode,
          identity,
          view,
          taskId,
          locale: initialLocale,
          theme: initialTheme,
          closable,
          routes,
          privileged: plan.privileged,
          portable: binding?.frame,
        }
        const host: BridgeHost = {
          identity,
          privileged: plan.privileged,
          routes,
          call: (method, args) => call(method, args, { timeoutMs: PLUGIN_CALL_TIMEOUT_MS }),
          invoke: (name, args) => rpc.daemon.plugin.invoke({ identity, name, args: args as never }),
          toast: (level, text) => (level === 'error' ? toast.error(text) : toast[level](text)),
          close: closable ? () => latest.current.onClose?.() : null,
          navigate: pluginNavigate,
          openUrl: (url) => {
            window.open(url, '_blank', 'noopener,noreferrer')
          },
          copy: (text) => {
            void copyText(text).then((copied) => {
              if (!copied) toast.error(latest.current.t('copyFileFailed'))
            })
          },
          audit: plan.package ? (action, target, outcome) => recordPluginAudit(identity, action, target, outcome) : undefined,
          portable: binding && { event: binding.event, image: binding.image },
        }
        const onMessage = (message: FromFrame) => {
          if (message.type === 'mounted') {
            setMounted(true)
            if (plan.package) recordPluginAudit(identity, 'desktop.load', `${view}/${plan.package.entry}`, 'ok')
          } else if (message.type === 'error') setError(message.message)
          else if (message.type === 'storage') {
            storage.write(message.key, message.value).catch((failure: unknown) => console.warn('plugin view storage write failed', failure))
          } else if (message.type === 'post') {
            try {
              handlePost(host, message.name, message.args)
            } catch (failure) {
              console.warn('plugin view post rejected', failure)
            }
          } else {
            const { id } = message
            handleCall(host, message.name, message.args).then(
              (value) => opened?.send({ type: 'reply', id, ok: true, value }),
              (failure: unknown) => {
                // 与 GPUI 一致：RPC 失败以错误详情 JSON reject。
                const text = failure instanceof RpcError && failure.data ? JSON.stringify(failure.data) : errorMessage(failure)
                opened?.send({ type: 'reply', id, ok: false, error: text })
              },
            )
          }
        }
        opened = openFrameChannel({
          host: window,
          frame: () => iframe.current?.contentWindow,
          boot: { runtime: plan.runtime.runtime, app: plan.app, package: plan.package, params, storage: storage.initial },
          onConnect: () => clearTimeout(timeout),
          onMessage,
        })
        channel.current = opened
        timeout = window.setTimeout(() => setError('plugin view frame did not respond'), HANDSHAKE_TIMEOUT_MS)
        setFrameDoc({ html: frameDocument(plan.runtime, plan.networkHosts, initialTheme.dark), privileged: plan.privileged })
      })
      .catch((failure: unknown) => {
        if (!disposed) setError(errorMessage(failure))
      })

    return () => {
      disposed = true
      clearTimeout(timeout)
      frames.cancel()
      opened?.close()
      if (channel.current === opened) channel.current = null
    }
  }, [load, identity, view, taskId, closable])

  useEffect(() => {
    channel.current?.send({ type: 'event', name: 'fluxdown.theme', data: theme })
  }, [theme])
  useEffect(() => {
    channel.current?.send({ type: 'event', name: 'fluxdown.locale', data: locale })
  }, [locale])
  const frame = portable?.frame
  useEffect(() => {
    if (frame) coalescer.current?.push(frame)
  }, [frame])

  if (error !== null) return <Notice text={t('pluginViewError', { message: error })} action={{ label: t('pluginViewReopen'), run: onRetry }} />
  return (
    <div
      className={cn('relative w-full', closable ? 'shrink-0' : 'h-full min-h-[240px]')}
      style={closable ? { height: `min(${height ?? 480}px, 70vh)` } : undefined}
    >
      {frameDoc ? (
        <iframe
          ref={iframe}
          title={title}
          srcDoc={frameDoc.html}
          sandbox="allow-scripts"
          allow={frameDoc.privileged ? 'clipboard-read *; clipboard-write *' : undefined}
          className="block size-full border-0"
        />
      ) : null}
      {mounted ? null : (
        <div className="absolute inset-0">
          <Loading />
        </div>
      )}
    </div>
  )
}
