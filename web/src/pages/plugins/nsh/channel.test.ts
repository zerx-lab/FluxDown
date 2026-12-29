import { describe, expect, test } from 'bun:test'
import { createFrameCoalescer, openFrameChannel } from './channel'
import type { FrameBoot, FromFrame } from './frameProtocol'

function fakeFrame() {
  const posts: { message: unknown; port: MessagePort | undefined }[] = []
  return {
    posts,
    postMessage: (message: unknown, _origin: string, transfer?: Transferable[]) => {
      posts.push({ message, port: transfer?.[0] as MessagePort | undefined })
    },
  }
}

const ready = (source: unknown, origin = 'null', data: unknown = { type: 'fluxdown:ready' }) =>
  Object.assign(new Event('message'), { source, origin, data })

describe('openFrameChannel', () => {
  test('hands the port only to the first ready message of its own opaque frame', async () => {
    const host = new EventTarget()
    const frame = fakeFrame()
    const received: FromFrame[] = []
    let connects = 0
    let arrive = () => {}
    const arrived = new Promise<void>((resolve) => (arrive = resolve))
    const channel = openFrameChannel({
      host: host as unknown as Window,
      frame: () => frame as unknown as Window,
      boot: {} as FrameBoot,
      onConnect: () => (connects += 1),
      onMessage: (message) => {
        received.push(message)
        arrive()
      },
    })
    channel.send({ type: 'event', name: 'fluxdown.locale', data: 'en' })
    host.dispatchEvent(ready(fakeFrame()))
    host.dispatchEvent(ready(frame, 'https://attacker.example'))
    host.dispatchEvent(ready(frame, 'null', { type: 'other' }))
    expect(frame.posts).toEqual([])
    host.dispatchEvent(ready(frame))
    host.dispatchEvent(ready(frame))
    expect(connects).toBe(1)
    expect(frame.posts.map((post) => post.message)).toEqual([{ type: 'fluxdown:init', boot: {} }])

    const port = frame.posts[0]?.port
    if (!port) throw new Error('port not transferred')
    const queued = new Promise((resolve) => (port.onmessage = (event) => resolve(event.data)))
    expect(await queued).toEqual({ type: 'event', name: 'fluxdown.locale', data: 'en' })
    port.postMessage({ type: 'mounted' })
    await arrived
    expect(received).toEqual([{ type: 'mounted' }])
    channel.close()
    port.close()
  })
})

test('frame coalescer sends only the latest value once per animation frame', () => {
  const scheduled: (() => void)[] = []
  const sent: number[] = []
  const frames = createFrameCoalescer<number>((value) => sent.push(value), (run) => scheduled.push(run), () => undefined)
  frames.push(1)
  frames.push(2)
  expect(scheduled.length).toBe(1)
  scheduled.shift()?.()
  frames.push(3)
  scheduled.shift()?.()
  expect(sent).toEqual([2, 3])
})
