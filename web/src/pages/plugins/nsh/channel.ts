// 父页一侧的握手：只认本 iframe 窗口发来的第一条就绪消息，之后只走 MessagePort。

import { FRAME_INIT, FRAME_READY } from './frameProtocol'
import type { FrameBoot, FromFrame, ToFrame } from './frameProtocol'

export function isFrameHandshake(event: Pick<MessageEvent, 'source' | 'origin' | 'data'>, frame: unknown): boolean {
  // 沙箱 iframe 是不透明源：`origin` 恒为字符串 "null"，跳转后也是。拦跳转靠页面的 `frame-src`。
  return frame !== null && frame !== undefined && event.source === frame && event.origin === 'null' && (event.data as { type?: unknown } | null)?.type === FRAME_READY
}

export interface FrameChannel {
  /** 握手完成前排队。 */
  send(message: ToFrame): void
  close(): void
}

export interface FrameChannelOptions {
  /** 接收握手的父窗口。 */
  host: Pick<Window, 'addEventListener' | 'removeEventListener'>
  frame(): Pick<Window, 'postMessage'> | null | undefined
  boot: FrameBoot
  /** 握手成功（iframe 脚本已加载）。 */
  onConnect(): void
  onMessage(message: FromFrame): void
}

export function openFrameChannel({ host, frame, boot, onConnect, onMessage }: FrameChannelOptions): FrameChannel {
  let port: MessagePort | null = null
  const queued: ToFrame[] = []
  const onReady = (event: MessageEvent) => {
    const target = frame()
    if (port !== null || !target || !isFrameHandshake(event, target)) return
    host.removeEventListener('message', onReady as EventListener)
    const channel = new MessageChannel()
    port = channel.port1
    port.onmessage = (message: MessageEvent<FromFrame>) => onMessage(message.data)
    // 不透明源只能用 `*`；端口只交给握手的这个窗口。
    target.postMessage({ type: FRAME_INIT, boot }, '*', [channel.port2])
    for (const message of queued.splice(0)) port.postMessage(message)
    onConnect()
  }
  host.addEventListener('message', onReady as EventListener)
  return {
    send(message) {
      if (port === null) queued.push(message)
      else port.postMessage(message)
    },
    close() {
      host.removeEventListener('message', onReady as EventListener)
      if (port !== null) {
        port.onmessage = null
        port.close()
      }
    },
  }
}

/** 每个动画帧至多发一次，只发最新值。 */
export function createFrameCoalescer<T>(
  send: (value: T) => void,
  schedule: (run: () => void) => number = requestAnimationFrame,
  cancel: (handle: number) => void = cancelAnimationFrame,
) {
  let latest: T
  let handle: number | null = null
  return {
    push(value: T): void {
      latest = value
      handle ??= schedule(() => {
        handle = null
        send(latest)
      })
    },
    cancel(): void {
      if (handle !== null) cancel(handle)
      handle = null
    },
  }
}
