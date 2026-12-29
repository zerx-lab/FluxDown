// 可移植视图会话，Web 与移动端共用（与界面库、连接实现无关；宿主经 `ViewHostDeps` 注入）。
// - 每个界面持有一个会话：显示时 `open`（`view.open`），移除时 `dispose`（`view.close`）；
// - `pluginViewFrame` 按 seq 应用，断档（seq != last+1）或应用失败改取 `view.snapshot`；
// - `pluginViewClosed` 标记会话结束（显示「已结束」+ 重新打开）；
// - 连接重新就绪（重连、快照整体替换）后对全部会话重取 snapshot，会话已不存在则重新 open；
// - 插件包修订号（`packageRevision`）变化（更新 / dev 重载）后，该插件全部已挂载会话自动重开，
//   含已因 `pluginUnloaded` 结束的（对应 GPUI `windows::plugin::remount_changed`）；
// - 每 30 s 对所有存活会话发 keepalive（daemon 90 s 无续期即关闭）。

import { RpcError, errorMessage } from '../../../lib/rpc/error'
import type {
  DaemonEvent,
  PluginDto,
  PluginViewEventParams,
  PluginViewKeepaliveParams,
  PluginViewOpenedDto,
  PluginViewOpenParams,
  PluginViewSessionParams,
  PluginViewSetLocaleParams,
  PluginViewSnapshotDto,
  ViewEventDto,
  ViewNode,
} from '../../../lib/rpc/protocol'
import { VIEW_CLOSE_REASON_REQUESTED, VIEW_ERROR_PROP, applyViewOps } from '../../../lib/rpc/protocol/pluginView'
import type { ViewEffect } from '../../../lib/rpc/protocol/pluginView'

export const KEEPALIVE_INTERVAL_MS = 30_000

export type SessionPhase = 'loading' | 'ready' | 'closed' | 'failed'

export interface ViewSessionState {
  phase: SessionPhase
  tree: ViewNode | null
  /** `failed` 时的错误文案。 */
  error: string | null
  /** 会话结束原因（`closed` / `expired` / `pluginUnloaded`）。 */
  reason: string | null
}

export interface ViewTarget {
  identity: string
  view: string
  taskId?: string
  locale: string
}

type PluginRevision = Pick<PluginDto, 'identity' | 'packageRevision'>

/** `daemon.plugin.view.*`。 */
export interface ViewMethods {
  viewOpen(params: PluginViewOpenParams): Promise<PluginViewOpenedDto>
  viewClose(params: PluginViewSessionParams): Promise<unknown>
  viewSnapshot(params: PluginViewSessionParams): Promise<PluginViewSnapshotDto>
  viewEvent(params: PluginViewEventParams): Promise<unknown>
  viewSetLocale(params: PluginViewSetLocaleParams): Promise<unknown>
  viewKeepalive(params: PluginViewKeepaliveParams): Promise<unknown>
}

export interface ViewHostDeps {
  /** 每次调用时读属性。 */
  methods: ViewMethods
  /** 语言切换、事件投递失败时提示。 */
  toast(error: unknown): void
  /** 打开失败时写在界面上的原因，插件脚本自己抛的除外；不给时用错误原文。 */
  describe?(error: unknown): string
  /** 帧里的 navigate 动作（`ctx.navigate()`）；目标是路由 id。 */
  navigate(target: string): void
  /** 把宿主的事件、连接状态与插件表转给 `hub`；有会话时调用一次，返回取消函数。 */
  watch(hub: ViewHub): () => void
  /** 插件当前的包修订号。 */
  revisionOf(identity: string): number | undefined
}

/**
 * open 应答之前就到达的会话动作（插件可在 `init` 里 `ctx.navigate()` / `ctx.close()`，这些事件与
 * open 应答走不同通道，可能先到）。只在有 open 进行中时缓存，登记会话时执行；全部 open 结束即清空。
 * daemon 向所有 UI 连接广播，别的客户端的会话也会落进来，故设上限。
 */
interface EarlyActions {
  effects: ViewEffect[]
  closed: string | null
}
const EARLY_SESSIONS_MAX = 32

/** 一个宿主连接上的全部会话：事件分发、重连重取、修订号重开与 keepalive。 */
export class ViewHub {
  private readonly live = new Map<string, PortableSession>()
  /** 已挂载（open 过且未 dispose）的会话，含已结束的；修订号变化时据此重开。 */
  private readonly mounted = new Set<PortableSession>()
  /** 每个插件最近一次见到的包修订号（只记 daemon 下发的值）。 */
  private readonly revisions = new Map<string, number>()
  private readonly early = new Map<string, EarlyActions>()
  private opening = 0
  private unwatch: (() => void) | null = null
  private keepaliveTimer: ReturnType<typeof setInterval> | undefined
  private lastPlugins: readonly PluginRevision[] | undefined

  constructor(
    readonly deps: ViewHostDeps,
    private wasReady: boolean,
  ) {}

  // ── 宿主转入 ──

  event(event: DaemonEvent): void {
    if (event.type === 'pluginViewFrame') {
      const session = this.live.get(event.data.session)
      const effects = event.data.effects ?? []
      if (session === undefined) {
        if (effects.length > 0) this.stashEarly(event.data.session, (actions) => actions.effects.push(...effects))
        return
      }
      // 动作帧：先执行 effects（不受 seq 影响），再按 seq 规则处理 ops。
      for (const effect of effects) this.runEffect(effect)
      session.applyFrame(event.data.seq, event.data.ops)
    } else if (event.type === 'pluginViewClosed') {
      const session = this.live.get(event.data.session)
      const { reason } = event.data
      if (session === undefined) this.stashEarly(event.data.session, (actions) => (actions.closed = reason))
      else session.handleClosed(reason)
    }
  }

  /** 重新进入就绪（重连 / 重新同步）：断线期间可能漏帧，全部重取；没打开成的再试一次。 */
  connection(ready: boolean): void {
    if (ready && !this.wasReady) {
      this.resyncAll()
      for (const session of [...this.mounted]) session.retryFailed()
    }
    this.wasReady = ready
  }

  resyncAll(): void {
    for (const session of [...this.live.values()]) void session.resync()
  }

  /** 插件表更新；同一份表不重复处理。 */
  plugins(plugins: readonly PluginRevision[] | undefined): void {
    if (plugins === undefined || plugins === this.lastPlugins) return
    this.lastPlugins = plugins
    void this.reopenOnRevisionChange(plugins)
  }

  /**
   * 某插件的包修订号相对上次见到的值变化，就重开它的全部已挂载会话；返回的 Promise 在全部重开结束后
   * 落定。插件暂时不可见 / 旧 daemon 不下发修订号时保留旧视图与旧基准，不触发重开。
   */
  async reopenOnRevisionChange(plugins: readonly PluginRevision[]): Promise<void> {
    const reopening: Promise<void>[] = []
    for (const plugin of plugins) {
      const next = plugin.packageRevision
      if (next === undefined) continue
      const previous = this.revisions.get(plugin.identity)
      this.revisions.set(plugin.identity, next)
      if (previous === undefined || previous === next) continue
      for (const session of this.mounted) {
        if (session.target.identity === plugin.identity) reopening.push(session.reopen())
      }
    }
    await Promise.all(reopening)
  }

  // ── 供 `PortableSession` ──

  runEffect(effect: ViewEffect): void {
    if (effect.kind !== 'navigate' || !('target' in effect) || typeof effect.target !== 'string') return
    this.deps.navigate(effect.target)
  }

  mount(session: PortableSession): void {
    if (this.mounted.has(session)) return
    this.mounted.add(session)
    const { identity } = session.target
    const revision = this.deps.revisionOf(identity)
    if (revision !== undefined) this.revisions.set(identity, revision)
  }

  unmount(session: PortableSession): void {
    this.mounted.delete(session)
  }

  register(id: string, session: PortableSession): void {
    this.live.set(id, session)
    this.ensureRunning()
  }

  unregister(id: string | null, session: PortableSession): void {
    if (id !== null && this.live.get(id) === session) this.live.delete(id)
    this.stopIfIdle()
  }

  /** open 进行中就订阅事件并缓存未知会话的动作：插件 init 里发出的动作可能先于应答到达。 */
  openStarted(): void {
    this.opening += 1
    this.ensureRunning()
  }

  openFinished(): void {
    this.opening -= 1
    if (this.opening === 0) this.early.clear()
    this.stopIfIdle()
  }

  takeEarly(id: string): EarlyActions | undefined {
    const actions = this.early.get(id)
    this.early.delete(id)
    return actions
  }

  private stashEarly(session: string, record: (actions: EarlyActions) => void): void {
    if (this.opening === 0) return
    let actions = this.early.get(session)
    if (actions === undefined) {
      if (this.early.size >= EARLY_SESSIONS_MAX) {
        console.warn('plugin view early actions dropped: too many pending sessions', session)
        return
      }
      actions = { effects: [], closed: null }
      this.early.set(session, actions)
    }
    record(actions)
  }

  private keepalive(): void {
    const sessions = [...this.live.keys()]
    if (sessions.length === 0) return
    void this.deps.methods.viewKeepalive({ sessions }).catch(() => undefined)
  }

  private ensureRunning(): void {
    this.unwatch ??= this.deps.watch(this)
    this.keepaliveTimer ??= setInterval(() => this.keepalive(), KEEPALIVE_INTERVAL_MS)
  }

  private stopIfIdle(): void {
    if (this.live.size > 0 || this.opening > 0 || this.mounted.size > 0) return
    this.unwatch?.()
    this.unwatch = null
    clearInterval(this.keepaliveTimer)
    this.keepaliveTimer = undefined
  }
}

const INITIAL: ViewSessionState = { phase: 'loading', tree: null, error: null, reason: null }

export class PortableSession {
  private state: ViewSessionState = INITIAL
  private id: string | null = null
  private seq = 0
  private disposed = false
  /** 每次 open / reopen 递增，用来丢弃过期的异步结果。 */
  private epoch = 0
  private resyncing = false
  private appliedLocale: string | null = null
  private localeSync: Promise<void> | null = null
  private readonly listeners = new Set<() => void>()

  /** 容器关闭处理（登录 / 设置弹窗等）；未设置则 requested 关闭显示「已结束」。 */
  onRequestClose?: () => void

  constructor(
    private readonly hub: ViewHub,
    readonly target: ViewTarget,
  ) {}

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  readonly getState = (): ViewSessionState => this.state

  get sessionId(): string | null {
    return this.id
  }

  private set(next: Partial<ViewSessionState>): void {
    this.state = { ...this.state, ...next }
    for (const listener of this.listeners) listener()
  }

  private register(id: string): void {
    this.id = id
    this.hub.register(id, this)
  }

  private unregister(): void {
    const id = this.id
    this.id = null
    this.hub.unregister(id, this)
  }

  /** Update the existing daemon session without reopening or re-running plugin initialization. */
  setLocale(locale: string): void {
    if (this.target.locale === locale) return
    this.target.locale = locale
    this.syncLocale()
  }

  private syncLocale(): void {
    const id = this.id
    if (id === null || this.localeSync !== null || this.disposed) return
    const epoch = this.epoch
    this.localeSync = (async () => {
      while (this.id === id && this.epoch === epoch && this.appliedLocale !== this.target.locale) {
        const locale = this.target.locale
        try {
          await this.hub.deps.methods.viewSetLocale({ session: id, locale })
          this.appliedLocale = locale
        } catch (error) {
          this.hub.deps.toast(error)
          if (this.target.locale === locale) return
        }
      }
    })().finally(() => {
      this.localeSync = null
      if (this.id !== id || this.epoch !== epoch) this.syncLocale()
    })
  }

  /** 打开（或重新打开）会话。 */
  async open(): Promise<void> {
    this.hub.mount(this)
    const epoch = ++this.epoch
    const openedLocale = this.target.locale
    this.appliedLocale = null
    this.unregister()
    this.set({ phase: 'loading', error: null, reason: null })
    this.hub.openStarted()
    try {
      const opened = await this.hub.deps.methods.viewOpen({
        identity: this.target.identity,
        view: this.target.view,
        taskId: this.target.taskId,
        locale: openedLocale,
      })
      if (this.disposed || epoch !== this.epoch) {
        this.hub.takeEarly(opened.session)
        void this.hub.deps.methods.viewClose({ session: opened.session }).catch(() => undefined)
        return
      }
      this.seq = opened.seq
      this.register(opened.session)
      this.appliedLocale = openedLocale
      this.set({ phase: 'ready', tree: opened.tree })
      this.syncLocale()
      const pending = this.hub.takeEarly(opened.session)
      if (pending !== undefined) {
        // 与 daemon 发出的先后一致：先执行动作，再处理关闭。
        for (const effect of pending.effects) this.hub.runEffect(effect)
        if (pending.closed !== null) this.handleClosed(pending.closed)
      }
    } catch (error) {
      if (this.disposed || epoch !== this.epoch) return
      const detail = error instanceof RpcError ? error.data?.pluginDetail : undefined
      const describe = this.hub.deps.describe ?? errorMessage
      this.set({ phase: 'failed', error: detail?.kind === 'scriptError' ? detail.message : describe(error) })
    } finally {
      this.hub.openFinished()
    }
  }

  /** 连上主机后：打开失败的重新打开。 */
  retryFailed(): void {
    if (this.state.phase === 'failed') void this.open()
  }

  /** 移除界面：关闭 daemon 会话。 */
  dispose(): void {
    this.disposed = true
    this.epoch += 1
    this.hub.unmount(this)
    const id = this.id
    this.unregister()
    this.listeners.clear()
    if (id !== null) void this.hub.deps.methods.viewClose({ session: id }).catch(() => undefined)
  }

  /** 插件包被替换后原地重开：先关掉仍存活的旧 daemon 会话，再 open。 */
  async reopen(): Promise<void> {
    if (this.disposed) return
    const id = this.id
    if (id !== null) void this.hub.deps.methods.viewClose({ session: id }).catch(() => undefined)
    await this.open()
  }

  /** 应用一帧；seq 非 last+1 或应用失败时改取 snapshot。 */
  applyFrame(seq: number, ops: Parameters<typeof applyViewOps>[1]): void {
    const tree = this.state.tree
    if (this.state.phase !== 'ready' || tree === null) return
    if (seq <= this.seq) return
    if (seq !== this.seq + 1) {
      void this.resync()
      return
    }
    try {
      const next = applyViewOps(tree, ops)
      this.seq = seq
      this.set({ tree: next })
    } catch {
      void this.resync()
    }
  }

  /** `pluginViewClosed`：插件主动 `ctx.close()` 且有可关闭容器 → 注销并交给容器；否则进入「已结束」。 */
  handleClosed(reason: string): void {
    if (reason === VIEW_CLOSE_REASON_REQUESTED && this.onRequestClose !== undefined) {
      const close = this.onRequestClose
      this.unregister()
      close()
      return
    }
    this.markClosed(reason)
  }

  markClosed(reason: string): void {
    this.unregister()
    this.set({ phase: 'closed', reason })
  }

  /** 重取 snapshot；会话已不存在则重新 open。 */
  async resync(): Promise<void> {
    const id = this.id
    if (id === null || this.resyncing || this.disposed) return
    this.resyncing = true
    const epoch = this.epoch
    try {
      const snapshot = await this.hub.deps.methods.viewSnapshot({ session: id })
      if (this.disposed || epoch !== this.epoch || this.id !== id) return
      this.seq = snapshot.seq
      this.set({ phase: 'ready', tree: snapshot.tree })
    } catch (error) {
      if (this.disposed || epoch !== this.epoch || this.id !== id) return
      // 传输层失败（断线 / 超时）等连接就绪后再取；会话确实不存在才重新 open。
      if (error instanceof RpcError && (error.appCode === 'unavailable' || error.appCode === 'timeout')) return
      this.resyncing = false
      await this.open()
    } finally {
      this.resyncing = false
    }
  }

  /** 投递视图事件（入队即返回；结果经帧送回）。 */
  send(node: string, event: ViewEventDto): void {
    const id = this.id
    if (id === null || this.state.phase !== 'ready') return
    void this.hub.deps.methods.viewEvent({ session: id, node, event }).catch((error: unknown) => {
      this.hub.deps.toast(error)
    })
  }
}

/** 根节点上的渲染错误（`p.__error`）。 */
export function viewError(tree: ViewNode | null): string | null {
  const value = tree?.p[VIEW_ERROR_PROP]
  return typeof value === 'string' && value !== '' ? value : null
}

/** 给画面编号：只在树变化时加一（渲染端按它判断插件是否回应了输入）。 */
export function frameRevisions(): (tree: ViewNode) => number {
  let shown: ViewNode | null = null
  let revision = 0
  return (tree) => {
    if (shown !== tree) {
      shown = tree
      revision += 1
    }
    return revision
  }
}
