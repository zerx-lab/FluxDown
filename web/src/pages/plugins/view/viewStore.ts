// Web 端的可移植视图会话：把当前连接接到共用实现（`viewSession.ts`），React 经 useSyncExternalStore 读取。

import { useSyncExternalStore } from 'react'
import { rpc, rpcStore, subscribeServiceEvents } from '../../../lib/rpc'
import type { DaemonEvent, EventFrame, PluginDto } from '../../../lib/rpc'
import { toast } from '../../../ui'
import type { ToastKind } from '../../../ui'
import { PortableSession, ViewHub } from './viewSession'
import type { ViewSessionState, ViewTarget } from './viewSession'

export { KEEPALIVE_INTERVAL_MS, viewError } from './viewSession'
export type { SessionPhase, ViewSessionState, ViewTarget } from './viewSession'

/** 从事件帧取出 daemon 事件（agent 转发的与 daemon 直出的两种形状）。 */
export function daemonEventOf(frame: EventFrame): DaemonEvent | null {
  const body = frame.event
  if (body.service === 'daemon') return body.event
  return body.event.type === 'daemon' ? body.event.data : null
}

let pluginNavigator: ((target: string) => void) | null = null

/** 注册主界面跳转器（外壳挂一次）；`null` 注销。未注册时 navigate 动作被忽略。 */
export function setPluginNavigator(fn: ((target: string) => void) | null): void {
  pluginNavigator = fn
}

/** 跳到主界面页面或插件页（路由 id）；外壳未注册跳转器时忽略。 */
export function pluginNavigate(target: string): void {
  if (pluginNavigator === null) {
    console.warn('plugin navigate ignored: no navigator registered', target)
    return
  }
  pluginNavigator(target)
}

function onFrame(frame: EventFrame): void {
  // agent 重连 daemon 后整体替换快照：断线期间可能漏帧。
  if (frame.event.service === 'agent' && frame.event.event.type === 'daemonSnapshotReplaced') {
    hub.resyncAll()
    return
  }
  const event = daemonEventOf(frame)
  if (event !== null) hub.event(event)
}

const hub = new ViewHub(
  {
    methods: rpc.daemon.plugin,
    toast: (error) => toast.error(error),
    navigate: pluginNavigate,
    revisionOf: (identity) => rpcStore.peek().snapshot?.daemon.plugins.find((plugin) => plugin.identity === identity)?.packageRevision,
    watch: (target) => {
      const unsubscribeEvents = subscribeServiceEvents(onFrame)
      const unsubscribeStore = rpcStore.subscribe(() => {
        const state = rpcStore.peek()
        target.connection(state.connection.phase === 'ready')
        target.plugins(state.snapshot?.daemon.plugins)
      })
      return () => {
        unsubscribeEvents()
        unsubscribeStore()
      }
    },
  },
  rpcStore.peek().connection.phase === 'ready',
)

export class ViewSession extends PortableSession {
  constructor(target: ViewTarget) {
    super(hub, target)
  }
}

/** 仅测试用：直接注入事件帧。 */
export const onPluginViewEventForTest = (frame: EventFrame): void => onFrame(frame)

export const reopenOnRevisionChange = (plugins: readonly Pick<PluginDto, 'identity' | 'packageRevision'>[]): Promise<void> =>
  hub.reopenOnRevisionChange(plugins)

export function useViewSession(session: ViewSession): ViewSessionState {
  return useSyncExternalStore(session.subscribe, session.getState, session.getState)
}

// ── toast ──

const TOAST_KINDS: readonly ToastKind[] = ['info', 'success', 'warning', 'error']

export function toastKind(level: string): ToastKind {
  return (TOAST_KINDS as readonly string[]).includes(level) ? (level as ToastKind) : 'info'
}

/** 订阅 `pluginToast` 事件并转为全局 toast（挂在外壳上，返回取消函数）。 */
export function startPluginToasts(): () => void {
  return subscribeServiceEvents((frame) => {
    const event = daemonEventOf(frame)
    if (event?.type !== 'pluginToast') return
    const { level, text } = event.data
    const kind = toastKind(level)
    if (kind === 'error') toast.error(text)
    else toast[kind](text)
  })
}
