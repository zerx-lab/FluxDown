import { afterEach, describe, expect, test } from 'bun:test'
import { fetchPluginImage } from './http'

const PNG = Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3])
const ID = '123e4567-e89b-42d3-a456-426614174000'
const originalFetch = globalThis.fetch
const originalSessionStorage = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage')

afterEach(() => {
  globalThis.fetch = originalFetch
  if (originalSessionStorage) Object.defineProperty(globalThis, 'sessionStorage', originalSessionStorage)
  else Reflect.deleteProperty(globalThis, 'sessionStorage')
})

describe('plugin image resources', () => {
  test('fetches the active-session route with bearer auth and bounded PNG bytes', async () => {
    Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: { getItem: () => 'web-secret' } })
    let requestedUrl = ''
    let request: RequestInit | undefined
    globalThis.fetch = async (input, init) => {
      requestedUrl = String(input)
      request = init
      return new Response(PNG, { headers: { 'Content-Type': 'image/png', 'Content-Length': String(PNG.byteLength) } })
    }

    const blob = await fetchPluginImage('active-session', ID, new AbortController().signal)
    expect(requestedUrl).toBe(`/api/web/plugin-images/active-session/${ID}`)
    expect(requestedUrl.includes('token=')).toBe(false)
    expect(new Headers(request?.headers).get('Authorization')).toBe('Bearer web-secret')
    expect(new Headers(request?.headers).get('Cache-Control')).toBe('no-store')
    expect(request?.cache).toBe('no-store')
    expect(request?.redirect).toBe('error')
    expect([...new Uint8Array(await blob.arrayBuffer())]).toEqual([...PNG])
  })

  test('cancels an oversized streamed response before buffering it', async () => {
    Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: { getItem: () => 'web-secret' } })
    let cancelled = false
    const oversized = new Uint8Array(4 * 1024 * 1024 + 1)
    oversized.set(PNG.subarray(0, 8))
    globalThis.fetch = async () => new Response(
      new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(oversized)
        },
        cancel() {
          cancelled = true
        },
      }),
      { headers: { 'Content-Type': 'image/png' } },
    )

    const error: unknown = await fetchPluginImage('active-session', ID, new AbortController().signal)
      .then(() => null, (error: unknown) => error)
    expect(error instanceof Error ? error.message : null).toBe('plugin image exceeds size limit')
    expect(cancelled).toBe(true)
  })
})
