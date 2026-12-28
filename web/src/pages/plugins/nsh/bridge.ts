// 契约里的 `HostCalls` / `HostPosts`。参数来自插件代码所在的 iframe，一律按不可信输入处理。
// 权限与目标检查与 `crates/plugin_ui/src/desktop.rs` 同规则。

import { RpcError, errorMessage } from '../../../lib/rpc/error'
import { pluginRouteId } from '../contributionsCore'
import type { HostPosts, ToastLevel, ViewEvent } from '../../../../../packages/plugin-ui/src/protocol'

const TOAST_LEVELS: readonly ToastLevel[] = ['info', 'success', 'warning', 'error']
const EXTERNAL_PROTOCOLS: Record<string, true> = { 'http:': true, 'https:': true, 'mailto:': true }

/** `host.post` 的调用名；只有一个入口的宿主（移动端组件事件）据此与 `host.call` 区分。 */
export const HOST_POSTS: Record<keyof HostPosts, true> = {
  'fluxdown.toast': true,
  'fluxdown.close': true,
  'fluxdown.navigate': true,
  'fluxdown.copy': true,
  'fluxdown.openUrl': true,
  'fluxdown.contentWidth': true,
}

/** 调用失败回给插件的文字。与 GPUI 一致：RPC 失败以错误详情 JSON reject。 */
export function callErrorText(failure: unknown): string {
  return failure instanceof RpcError && failure.data ? JSON.stringify(failure.data) : errorMessage(failure)
}

export interface BridgeHost {
  identity: string
  privileged: boolean
  /** `navigate()` 可接受的目标：内置页名与本插件的 `view:<id>`。 */
  routes: readonly string[]
  call(method: string, params: object | undefined): Promise<unknown>
  invoke(name: string, args: unknown): Promise<unknown>
  toast(level: ToastLevel, text: string): void
  /** 承载容器不能关闭时为 null。 */
  close: (() => void) | null
  navigate(routeId: string): void
  openUrl(url: string): void
  copy(text: string): void
  /** 画面跟着旧桌面脚本需要的宽度加宽；宽度固定的宿主不给。 */
  widen?(width: number): void
  /** 插件代码触发的特权动作审计；可移植视图不记。 */
  audit?(action: string, target: string, outcome: 'ok' | 'denied'): void
  portable?: {
    event(node: string, event: ViewEvent): void
    image(id: string): Promise<string>
  }
}

function fields(args: unknown): Record<string, unknown> {
  return typeof args === 'object' && args !== null ? (args as Record<string, unknown>) : {}
}

function text(value: unknown, name: string): string {
  if (typeof value !== 'string') throw new TypeError(`${name} 必须是字符串`)
  return value
}

export async function handleCall(host: BridgeHost, name: string, args: unknown): Promise<unknown> {
  const input = fields(args)
  if (name === 'fluxdown.call') {
    const method = text(input.method, 'fluxdown.call: method')
    const allowed = method.startsWith('daemon.') || method.startsWith('agent.')
    host.audit?.('desktop.call', method, host.privileged && allowed ? 'ok' : 'denied')
    if (!host.privileged) throw new Error('fluxdown.call: requires the desktop permission')
    if (!allowed) throw new Error(`fluxdown.call: \`${method}\` is not allowed; only daemon.* and agent.* methods`)
    const { params } = input
    if (params !== undefined && params !== null && typeof params !== 'object') throw new TypeError('fluxdown.call: params 必须是对象')
    return host.call(method, params ?? undefined)
  }
  if (name === 'fluxdown.invoke') {
    const handler = text(input.name, 'fluxdown.invoke: name')
    host.audit?.('desktop.invoke', handler, 'ok')
    return host.invoke(handler, input.args ?? null)
  }
  if (name === 'portable.event' && host.portable) {
    const event = fields(input.event)
    text(event.type, 'portable.event: type')
    host.portable.event(text(input.node, 'portable.event: node'), event as unknown as ViewEvent)
    return null
  }
  if (name === 'portable.image' && host.portable) return host.portable.image(text(input.id, 'portable.image: id'))
  throw new Error(`unknown host call \`${name}\``)
}

/** 归一化后的外部链接；协议不在允许列表时抛错。 */
export function externalUrl(value: unknown): string {
  const url = new URL(text(value, 'fluxdown.openUrl: url'))
  if (!EXTERNAL_PROTOCOLS[url.protocol]) throw new Error(`fluxdown.openUrl: \`${url.protocol}\` is not allowed`)
  return url.href
}

export function handlePost(host: BridgeHost, name: string, args: unknown): void {
  const input = fields(args)
  if (name === 'fluxdown.toast') {
    const level = TOAST_LEVELS.find((item) => item === input.level) ?? 'info'
    host.toast(level, text(input.text, 'fluxdown.toast: text'))
  } else if (name === 'fluxdown.close') host.close?.()
  else if (name === 'fluxdown.navigate') {
    const target = text(input.target, 'fluxdown.navigate: target')
    if (!host.routes.includes(target)) throw new Error(`fluxdown.navigate: unknown target ${JSON.stringify(target)}`)
    host.navigate(target.startsWith('view:') ? pluginRouteId(host.identity, target.slice('view:'.length)) : target)
  } else if (name === 'fluxdown.openUrl') host.openUrl(externalUrl(input.url))
  // 只写不读：读剪贴板须走应用自身的 `clipboard` 能力（仅 `desktop` 权限插件）。
  else if (name === 'fluxdown.copy') host.copy(text(input.text, 'fluxdown.copy: text'))
  else if (name === 'fluxdown.contentWidth') {
    if (typeof input.width === 'number' && Number.isFinite(input.width)) host.widen?.(input.width)
  }
  else throw new Error(`unknown host post \`${name}\``)
}
