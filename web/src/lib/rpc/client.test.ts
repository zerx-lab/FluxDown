import { afterEach, beforeEach, describe, expect, jest, spyOn, test } from 'bun:test'
import { call, retryConnection, startConnection, stopConnection, subscribeServiceEvents } from './client'
import { rpc } from './methods'
import { METHOD } from './protocol/method'
import { rpcStore } from './store'
import { describeUploadError, recordingFailure } from '../rpcErrorText'
import { DiagnosticSession } from '../diagnosticSession'
import type { DiagnosticState } from '../diagnosticSession'
import { reviewProjection } from '../downloadDiagnostics'
import { shallowEqual } from './hooks'

type Request = { id: number; method: string; params?: Record<string, unknown> }

class MockWebSocket {
  static readonly CONNECTING = 0
  static readonly OPEN = 1
  static readonly CLOSING = 2
  static readonly CLOSED = 3
  static instances: MockWebSocket[] = []
  readyState = MockWebSocket.CONNECTING
  protocol = 'fluxdown.rpc.v1'
  onopen: (() => void) | null = null
  onmessage: ((event: { data: string }) => void) | null = null
  onclose: ((event: { code: number; reason: string }) => void) | null = null
  onerror: (() => void) | null = null
  sent: Request[] = []

  constructor(readonly url: string, readonly protocols: string[]) {
    MockWebSocket.instances.push(this)
  }

  open(): void {
    this.readyState = MockWebSocket.OPEN
    this.onopen?.()
  }

  send(text: string): void {
    this.sent.push(JSON.parse(text) as Request)
  }

  // A browser close handshake need not deliver onclose immediately.
  close(): void {
    this.readyState = MockWebSocket.CLOSING
  }

  closed(code = 1006, reason = ''): void {
    this.readyState = MockWebSocket.CLOSED
    this.onclose?.({ code, reason })
  }

  reply(method: string, result: unknown): void {
    const request = this.sent.findLast((item) => item.method === method)
    if (!request) throw new Error(`missing request: ${method}`)
    this.onmessage?.({ data: JSON.stringify({ jsonrpc: '2.0', id: request.id, result }) })
  }

  fail(method: string, code: string, reason?: string): void {
    const request = this.sent.findLast((item) => item.method === method)
    if (!request) throw new Error(`missing request: ${method}`)
    this.onmessage?.({
      data: JSON.stringify({ id: request.id, error: { code: -32000, message: code, data: { code, reason } } }),
    })
  }
}

const globals = ['WebSocket', 'window', 'document', 'location'] as const
const descriptors = new Map(globals.map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)]))
const flush = async () => {
  for (let i = 0; i < 10; i++) await Promise.resolve()
}
const snapshot = {
  epoch: 'epoch',
  sequence: 0,
  body: {
    role: 'agent',
    snapshot: {
      daemonConnected: true,
      daemon: { tasks: [], queuePositions: [], taskRuntime: {}, runtimeStats: { downloadPolicyEpoch: 0 } },
    },
  },
}

function start(): MockWebSocket {
  startConnection('test-token')
  return MockWebSocket.instances[MockWebSocket.instances.length - 1]!
}

async function hello(ws: MockWebSocket): Promise<void> {
  ws.open()
  ws.reply('system.hello', { protocolVersion: 1 })
  await flush()
}

async function ready(ws: MockWebSocket): Promise<void> {
  await hello(ws)
  ws.reply('system.snapshot', snapshot)
  await flush()
}

beforeEach(() => {
  jest.useFakeTimers()
  MockWebSocket.instances = []
  Object.defineProperties(globalThis, {
    WebSocket: { configurable: true, writable: true, value: MockWebSocket },
    window: { configurable: true, value: new EventTarget() },
    document: { configurable: true, value: new EventTarget() },
    location: { configurable: true, value: { protocol: 'http:', host: 'localhost:17800' } },
  })
})

afterEach(async () => {
  stopConnection()
  await flush()
  jest.restoreAllMocks()
  jest.useRealTimers()
  for (const key of globals) {
    const descriptor = descriptors.get(key)
    if (descriptor) Object.defineProperty(globalThis, key, descriptor)
    else Reflect.deleteProperty(globalThis, key)
  }
})

describe('diagnostic confirmation boundaries', () => {
  const report = { taskId: 'task', reportId: 'first', findings: [], checks: ['directory', 'current'], summary: '' }
  const plan = { ticket: 'once', target: '/downloads', checks: ['directory'] }
  const prefix = 'agent.downloadDiagnostics.'
  async function setup() {
    const ws = start()
    await ready(ws)
    const states: DiagnosticState[] = []
    const session = new DiagnosticSession('task', () => true, (state) => states.push(state))
    const quick = session.snapshot()
    ws.reply(prefix + 'snapshot', report)
    await quick
    return { ws, session, states }
  }

  for (const [check, reason, notice] of [
    ['directory', 'saveDirUnavailable', 'diagDirectoryUnavailable'],
    ['directory', undefined, 'webDiagFailed'],
    ['current', 'saveDirUnavailable', 'webDiagFailed'],
  ] as const) {
    test(`${check} plan failure (${reason ?? 'stale'}) never offers confirmation`, async () => {
      const { ws, session, states } = await setup()
      const request = session.plan(check)
      ws.fail(prefix + 'plan', 'unavailable', reason)
      await request
      expect(states.at(-1)).toEqual({ phase: 'failed', notice })
      await session.run()
      expect(ws.sent.some(item => item.method === prefix + 'run')).toBe(false)
      session.dispose()
    })
  }

  for (const action of ['run', 'cancel', 'expire'] as const) {
    test(`a scheduled confirmation can ${action} after crossing the local deadline without any host event`, async () => {
      let now = 1_000_000
      spyOn(Date, 'now').mockImplementation(() => now)
      const ws = start()
      await hello(ws)
      const daemon = {
        ...snapshot.body.snapshot.daemon, config: { revision: 1 }, queues: [], pendingSelections: [],
        tasks: [{ taskId: 'task', status: 0, queueId: '', properties: { scheduledAt: 1001 } }],
        queuePositions: [{ taskId: 'task', position: 1, order: 10 }],
      }
      ws.reply('system.snapshot', { ...snapshot, body: { ...snapshot.body, snapshot: { daemonConnected: true, daemon } } })
      await flush()
      const { select, watch } = reviewProjection('task')
      const context = select(rpcStore.peek())!
      const states: DiagnosticState[] = []
      const session = new DiagnosticSession('task', () => shallowEqual(select(rpcStore.peek()), context), (state) => {
        states.push(state)
        if (state.phase === 'ready' && state.report) watch(context, rpcStore.peek(), state.report.findings)
      })
      const quick = session.snapshot()
      ws.reply(prefix + 'snapshot', { ...report, findings: [{ code: 'scheduled', layer: 'policy', level: 'info' }] })
      await quick
      const planning = session.plan('directory')
      ws.reply(prefix + 'plan', plan)
      await planning
      expect(states.at(-1)?.phase).toBe('confirming')
      now = 1_002_000
      if (action === 'expire') {
        for (let interval = 0; interval < 2; interval++) {
          jest.advanceTimersByTime(25_000)
          ws.reply('system.ping', {})
          await flush()
        }
        jest.advanceTimersByTime(10_001)
        expect(ws.sent.at(-1)).toMatchObject({ method: prefix + 'cancel', params: { ticket: 'once' } })
        ws.reply(prefix + 'cancel', {})
        await flush()
        expect(states.at(-1)?.notice).toBe('webDiagExpired')
      } else {
        const done = session[action]()
        expect(ws.sent.at(-1)).toMatchObject({ method: prefix + action, params: { ticket: 'once' } })
        ws.reply(prefix + action, action === 'run' ? { ...report, reportId: 'checked' } : {})
        await done
        expect(states.at(-1)).toMatchObject(action === 'run'
          ? { phase: 'ready', report: { reportId: 'checked' } }
          : { phase: 'ready', notice: 'webDiagCancelled' })
      }
      session.dispose()
    })
  }

  test('replacing the scope revokes even a plan which arrives after leaving', async () => {
    const { ws, session, states } = await setup()
    const pending = session.plan('directory')
    session.dispose()
    ws.reply(prefix + 'plan', plan)
    await flush()
    expect(ws.sent.at(-1)).toMatchObject({ method: prefix + 'cancel', params: { ticket: 'once' } })
    ws.reply(prefix + 'cancel', null)
    await pending
    expect(states.some((state) => state.plan)).toBe(false)
    expect(ws.sent.some((request) => request.method === prefix + 'run')).toBe(false)
  })

  test('a rejected plan leaves quick diagnosis available and only the refreshed report can plan again', async () => {
    const { ws, session, states } = await setup()
    const old = states.at(-1)!.report!
    const pending = session.plan('directory')
    ws.fail(prefix + 'plan', 'failedPrecondition')
    await pending
    expect(states.at(-1)).toEqual({ phase: 'failed', notice: 'webDiagFailed' })
    expect(session.owns(old)).toBe(false)
    const refresh = session.snapshot()
    expect(ws.sent.at(-1)).toMatchObject({ method: prefix + 'snapshot', params: { taskId: 'task' } })
    ws.reply(prefix + 'snapshot', { ...report, reportId: 'fresh' })
    await refresh
    expect(session.owns(states.at(-1)!.report!)).toBe(true)
    const retry = session.plan('current')
    expect(ws.sent.at(-1)).toMatchObject({ method: prefix + 'plan', params: { reportId: 'fresh', checks: ['current'] } })
    ws.reply(prefix + 'plan', { ...plan, checks: ['current'] })
    await retry
    expect(states.at(-1)?.phase).toBe('confirming')
    const cancel = session.cancel()
    ws.reply(prefix + 'cancel', {})
    await cancel
    session.dispose()
  })

  test('a route substitution cannot upgrade an ordinary probe to direct access', async () => {
    const { ws, session, states } = await setup()
    const pending = session.plan('current')
    ws.reply(prefix + 'plan', { ...plan, checks: ['direct'] })
    await flush()
    ws.reply(prefix + 'cancel', {})
    await pending
    await session.run()
    expect(states.at(-1)?.phase).toBe('failed')
    expect(ws.sent.some((request) => request.method === prefix + 'run')).toBe(false)
  })

  test('old actions expire when a recheck starts, even if the report id is reused', async () => {
    const { ws, session, states } = await setup()
    const old = states.at(-1)!.report!
    expect(session.owns(old)).toBe(true)
    const next = session.snapshot()
    expect(session.owns(old)).toBe(false)
    ws.reply(prefix + 'snapshot', { ...report, findings: [{ code: 'paused', layer: 'task', level: 'info' }] })
    await next
    const updated = states.at(-1)!.report!
    expect(session.owns(old)).toBe(false)
    expect(session.owns(updated)).toBe(true)
    session.dispose()
    expect(session.owns(updated)).toBe(false)
  })

  test('double confirmation consumes a ticket once and cancellation clears both old and late reports', async () => {
    const { ws, session, states } = await setup()
    const pending = session.plan('directory')
    ws.reply(prefix + 'plan', plan)
    await pending
    expect(states.at(-1)?.phase).toBe('confirming')
    expect(ws.sent.some((request) => request.method === prefix + 'run')).toBe(false)
    const run = session.run()
    await session.run()
    const cancel = session.cancel()
    ws.reply(prefix + 'cancel', {})
    await cancel
    ws.reply(prefix + 'run', { ...report, reportId: 'late' })
    await run
    expect(ws.sent.filter((request) => request.method === prefix + 'run').map((request) => request.params)).toEqual([{ ticket: 'once' }])
    expect(states.at(-1)).toMatchObject({ phase: 'ready', notice: 'webDiagCancelled' })
    expect(states.at(-1)?.report).toBeUndefined()
  })

  test('an expired confirmation revokes the ticket without touching the directory', async () => {
    const { ws, session, states } = await setup()
    const pending = session.plan('directory')
    ws.reply(prefix + 'plan', plan)
    await pending
    for (let interval = 0; interval < 2; interval++) {
      jest.advanceTimersByTime(25_000)
      ws.reply('system.ping', {})
      await flush()
    }
    jest.advanceTimersByTime(10_001)
    await session.run()
    expect(ws.sent.some((request) => request.method === prefix + 'run')).toBe(false)
    ws.reply(prefix + 'cancel', {})
    await flush()
    expect(states.at(-1)?.notice).toBe('webDiagExpired')
    expect(states.at(-1)?.report).toBeUndefined()
  })

  test('after reconnect, an obsolete owner cannot send a cancellation or run on the new socket', async () => {
    const { ws, session } = await setup()
    const pending = session.plan('directory')
    ws.reply(prefix + 'plan', plan)
    await pending
    stopConnection()
    const replacement = start()
    await ready(replacement)
    session.dispose()
    await session.run()
    expect(replacement.sent.some((request) => request.method.startsWith(prefix))).toBe(false)
  })
})

describe('RPC connection lifecycle', () => {
  test('manual retry replaces CONNECTING socket; queued old callbacks are isolated', async () => {
    const old = start()
    const oldOpen = old.onopen!
    const oldMessage = old.onmessage!
    const oldClose = old.onclose!
    retryConnection()
    expect(MockWebSocket.instances).toHaveLength(2)
    expect(old.readyState).toBe(MockWebSocket.CLOSING)
    const current = MockWebSocket.instances[1]!
    await ready(current)
    const pending = call('test.read')
    const id = current.sent.findLast((item) => item.method === 'test.read')!.id
    oldOpen()
    oldMessage({ data: JSON.stringify({ id, result: 'stale' }) })
    oldClose({ code: 1000, reason: 'service-quit' })
    current.reply('test.read', 'current')
    expect(await pending).toBe('current')
    expect(old.sent).toHaveLength(0)
    expect(rpcStore.peek().connection.phase).toBe('ready')
  })

  test('manual retry does not replace a healthy OPEN socket', async () => {
    const ws = start()
    await ready(ws)
    retryConnection()
    expect(MockWebSocket.instances).toHaveLength(1)
    expect(rpcStore.peek().connection.phase).toBe('ready')
  })

  for (const stage of ['hello', 'snapshot'] as const) {
    test(`manual retry replaces an OPEN socket stalled during ${stage}`, async () => {
      const ws = start()
      if (stage === 'hello') ws.open()
      else await hello(ws)
      retryConnection()
      expect(ws.readyState).toBe(MockWebSocket.CLOSING)
      expect(MockWebSocket.instances).toHaveLength(2)
      await ready(MockWebSocket.instances[1]!)
      expect(rpcStore.peek().connection.phase).toBe('ready')
    })

    test(`${stage} timeout retries without waiting for close and rejects pending calls`, async () => {
      const ws = start()
      if (stage === 'hello') ws.open()
      else await hello(ws)
      let outcome: unknown
      if (stage === 'snapshot') {
        void call('test.long', undefined, { timeoutMs: 120_000 }).catch((error: unknown) => { outcome = error })
      }
      jest.advanceTimersByTime(30_000)
      await flush()
      expect(ws.readyState).toBe(MockWebSocket.CLOSING)
      expect(rpcStore.peek().connection.phase).toBe('reconnecting')
      expect(rpcStore.peek().connection.attempt).toBe(1)
      if (stage === 'snapshot') expect(outcome).toMatchObject({ data: { code: 'unavailable' } })
      jest.advanceTimersByTime(1_000)
      expect(MockWebSocket.instances).toHaveLength(2)
    })

    test(`closing during ${stage} schedules exactly one retry`, async () => {
      const ws = start()
      if (stage === 'hello') ws.open()
      else await hello(ws)
      ws.closed()
      await flush()
      expect(rpcStore.peek().connection.attempt).toBe(1)
      jest.advanceTimersByTime(1_000)
      expect(MockWebSocket.instances).toHaveLength(2)
    })
  }

  test('fatal snapshot error immediately rejects other pending RPCs', async () => {
    const ws = start()
    await hello(ws)
    let outcome: unknown
    void call('test.long').catch((error: unknown) => { outcome = error })
    ws.fail('system.snapshot', 'unauthorized')
    await flush()
    expect(rpcStore.peek().connection.phase).toBe('unauthorized')
    expect(outcome).toMatchObject({ data: { code: 'unavailable' } })
    jest.advanceTimersByTime(60_000)
    expect(MockWebSocket.instances).toHaveLength(1)
  })

  test('stop rejects pending RPCs and ignores already queued responses', async () => {
    const ws = start()
    await ready(ws)
    const message = ws.onmessage!
    const pending = call('test.read').catch((error: unknown) => error)
    stopConnection()
    message({ data: JSON.stringify({ id: ws.sent.at(-1)!.id, result: 'late' }) })
    expect(await pending).toMatchObject({ data: { code: 'unavailable' } })
    expect(rpcStore.peek().connection.phase).toBe('idle')
    jest.advanceTimersByTime(60_000)
    expect(MockWebSocket.instances).toHaveLength(1)
  })

  test('disconnect loses receipts for pending requests but cannot send a subsequent request', async () => {
    const ws = start()
    await ready(ws)
    const pending = call('test.write').catch((error: unknown) => error)
    ws.closed()
    const disconnected = call('test.later').catch((error: unknown) => error)
    expect(await pending).toMatchObject({ data: { code: 'unavailable' }, requestDelivery: 'receiptLost' })
    expect(await disconnected).toMatchObject({ data: { code: 'unavailable' }, requestDelivery: 'notSent' })
    expect(ws.sent.slice(-1).map((request) => request.method)).toEqual(['test.write'])
  })

  test('disconnect retires an unconfirmed FLV draft but leaves an unsent draft editable', async () => {
    const ws = start()
    await ready(ws)
    const params = { request: { url: 'https://example.test/live' } }
    const attempt = () => rpc.daemon.task.recordFlv(params).catch((error: unknown) => recordingFailure(error, (key) => key))
    const pending = attempt()
    ws.closed()
    expect(await pending).toEqual({ dismiss: true, message: 'recordHttpFlvReceiptLost' })
    expect(await attempt()).toEqual({ dismiss: false, message: 'localServiceDisconnected' })
    expect(ws.sent.filter(({ method }) => method === METHOD.DAEMON_TASK_RECORD_FLV)).toHaveLength(1)
  })

  for (const result of [null, {}, { taskId: 42 }, { taskId: '' }, { taskId: ' \t' }]) {
    test(`invalid FLV receipt ${JSON.stringify(result)} retires the draft without retrying`, async () => {
      const ws = start()
      await ready(ws)
      const baseline = ws.sent.length
      const pending = rpc.daemon.task.recordFlv({ request: { url: 'https://example.test/live' } })
        .catch((error: unknown) => recordingFailure(error, (key) => key))
      ws.reply(METHOD.DAEMON_TASK_RECORD_FLV, result)
      expect(await pending).toEqual({ dismiss: true, message: 'recordHttpFlvReceiptLost' })
      expect(ws.sent.slice(baseline).map(({ method }) => method)).toEqual([METHOD.DAEMON_TASK_RECORD_FLV])
    })
  }

  test('a confirmed FLV recording returns its task ID', async () => {
    const ws = start()
    await ready(ws)
    const pending = rpc.daemon.task.recordFlv({ request: { url: 'https://example.test/live' } })
    ws.reply(METHOD.DAEMON_TASK_RECORD_FLV, { taskId: 'recording-1' })
    expect(await pending).toEqual({ taskId: 'recording-1' })
  })

  test('an agent reporting a lost daemon reply also retires the FLV draft', async () => {
    const ws = start()
    await ready(ws)
    const pending = rpc.daemon.task.recordFlv({ request: { url: 'https://example.test/live' } }).catch((error: unknown) => error)
    const error = { code: -32000, message: 'agent RPC failed', data: { code: 'unavailable', reason: 'rpcReplyLost', retryable: true } }
    ws.onmessage?.({ data: JSON.stringify({ jsonrpc: '2.0', id: ws.sent.at(-1)!.id, error }) })
    expect(recordingFailure(await pending, (key) => key)).toEqual({ dismiss: true, message: 'recordHttpFlvReceiptLost' })
  })

  test('a synchronous socket send failure leaves the request unsent', async () => {
    const ws = start()
    await ready(ws)
    ws.send = () => { throw new Error('send failed') }
    expect(await call('test.write').catch((error: unknown) => error)).toMatchObject({
      data: { code: 'unavailable' }, method: 'test.write', requestDelivery: 'notSent',
    })
    expect(ws.sent.some((request) => request.method === 'test.write')).toBe(false)
  })

  test('service quit rejects pending RPCs, stays stopped, and permits manual retry', async () => {
    const ws = start()
    await ready(ws)
    const pending = call('test.read').catch((error: unknown) => error)
    ws.closed(1000, 'service-quit')
    expect(await pending).toMatchObject({ data: { code: 'unavailable' } })
    expect(rpcStore.peek().connection.phase).toBe('stopped')
    jest.advanceTimersByTime(60_000)
    expect(MockWebSocket.instances).toHaveLength(1)
    retryConnection()
    expect(MockWebSocket.instances).toHaveLength(2)
  })

  test('ordinary RPC timeout rejects only that request and ignores a late response', async () => {
    const ws = start()
    await ready(ws)
    const pending = call('test.slow', undefined, { timeoutMs: 100 }).catch((error: unknown) => error)
    jest.advanceTimersByTime(100)
    expect(await pending).toMatchObject({ data: { code: 'timeout' }, method: 'test.slow', requestDelivery: 'receiptLost' })
    ws.reply('test.slow', 'late')
    const next = call('test.read')
    ws.reply('test.read', 'ok')
    expect(await next).toBe('ok')
    expect(rpcStore.peek().connection.phase).toBe('ready')
  })

  for (const error of [
    { code: -32601, message: 'Method not found: daemon.task.recordFlv' },
    { code: -32000, message: 'agent RPC failed', data: { code: 'unsupported', retryable: false } },
  ]) {
    test(`legacy recording rejection (${error.code}) shows the upgrade hint without falling back`, async () => {
      const ws = start()
      await ready(ws)
      const baseline = ws.sent.length
      const params = {
        request: { url: 'https://example.test/live', saveDir: '/dl', queueId: 'later', startPaused: true, proxyUrl: 'direct://' },
      }
      const pending = rpc.daemon.task.recordFlv(params).catch((error: unknown) => error)
      const request = ws.sent[baseline]
      expect(request).toMatchObject({ method: 'daemon.task.recordFlv', params })
      ws.onmessage?.({ data: JSON.stringify({ jsonrpc: '2.0', id: request.id, error }) })
      const failure = await pending
      expect(failure).toMatchObject(error)
      expect(describeUploadError(failure, (key) => key)).toBe('recordHttpFlvUnsupported')
      expect(ws.sent.slice(baseline).map((item) => item.method)).toEqual(['daemon.task.recordFlv'])
    })
  }

  test('unsupported ordinary creation does not suggest an FLV upgrade', async () => {
    const ws = start()
    await ready(ws)
    const pending = rpc.daemon.task.create({ request: { url: 'https://example.test/a.flv' } }).catch((error: unknown) => error)
    ws.fail(METHOD.DAEMON_TASK_CREATE, 'unsupported')
    expect(describeUploadError(await pending, (key) => key)).toBe('localServiceActionFailed')
  })

  test('queued RSS download awaits its receipt without blocking controls', async () => {
    const ws = start()
    await ready(ws)
    const pending = rpc.daemon.rss.itemAction({ sourceId: 's', action: 'download', guids: ['a'] })
    jest.advanceTimersByTime(136_000)
    const control = call('test.read')
    ws.reply('test.read', 'ready')
    expect(await control).toBe('ready')
    const receipt = { ok: true, done: 1, failed: 0 }
    ws.reply(METHOD.DAEMON_RSS_ITEM_ACTION, receipt)
    expect(await pending).toEqual(receipt)
  })

  test('a remote directory can finish its second scan after an ordinary feed has timed out', async () => {
    const ws = start()
    await ready(ws)
    const feed = rpc.daemon.rss.validate({ url: 'https://host/feed' }).catch((error: unknown) => error)
    const remote = rpc.daemon.rss.validate({ url: 'davs://host/files/', providerId: 'fluxdown.dav' }, true)
      .catch((error: unknown) => error)
    jest.advanceTimersByTime(32_000)
    expect(await feed).toMatchObject({ data: { code: 'timeout' } })
    const response = { url: 'davs://host/files/', feedTitle: 'files', items: [], error: '' }
    ws.reply(METHOD.DAEMON_RSS_VALIDATE, response)
    expect(await remote).toEqual(response)
  })

  test('re-download still accepts a recreation receipt after the normal RPC deadline', async () => {
    const ws = start()
    await ready(ws)
    const recreate = { request: { url: 'https://example.test/a.bin' } }
    const pending = rpc.daemon.task.restartFile({ taskId: 'completed', recreateIfPresent: true, recreate })
      .catch((error: unknown) => error)
    jest.advanceTimersByTime(31_000)
    ws.reply(METHOD.DAEMON_TASK_RESTART_FILE, true)
    expect(await pending).toBe(true)
  })

  test('a queued snapshot continuation cannot publish ready after socket close', async () => {
    const ws = start()
    await hello(ws)
    ws.reply('system.snapshot', snapshot)
    ws.closed()
    await flush()
    expect(rpcStore.peek().connection.phase).toBe('reconnecting')
    expect(rpcStore.peek().snapshot).toBeNull()
    expect(rpcStore.peek().connection.attempt).toBe(1)
  })

  test('a retained snapshot stays stale until the reconnect snapshot arrives', async () => {
    const first = start()
    await ready(first)
    const retained = rpcStore.peek().snapshot
    first.closed()
    await flush()
    jest.advanceTimersByTime(1_000)
    const next = MockWebSocket.instances[1]!
    await hello(next)
    expect(rpcStore.peek().snapshot).toBe(retained)
    expect(rpcStore.peek().connection.phase).toBe('syncing')
    next.reply('system.snapshot', snapshot)
    await flush()
    expect(rpcStore.peek().connection.phase).toBe('ready')
  })

  test('event gaps make the retained snapshot stale during resync, and allow retry', async () => {
    const ws = start()
    await ready(ws)
    ws.onmessage?.({ data: JSON.stringify({
      method: 'service.event',
      params: { epoch: 'epoch', sequence: 2, event: { service: 'agent', event: { type: 'daemonConnectionChanged', data: false } } },
    }) })
    expect(rpcStore.peek().connection.phase).toBe('syncing')
    expect(rpcStore.peek().snapshot).not.toBeNull()
    retryConnection()
    expect(MockWebSocket.instances).toHaveLength(2)
    await ready(MockWebSocket.instances[1]!)
    expect(rpcStore.peek().connection.phase).toBe('ready')
  })

  test('an old upgrade probe cannot mark a replacement socket unauthorized', async () => {
    let resolveProbe!: (response: Response) => void
    spyOn(globalThis, 'fetch').mockImplementation(() => new Promise<Response>((resolve) => { resolveProbe = resolve }))
    const ws = start()
    ws.closed()
    retryConnection()
    const current = MockWebSocket.instances[1]!
    await ready(current)
    resolveProbe(new Response('', { status: 401 }))
    await flush()
    expect(rpcStore.peek().connection.phase).toBe('ready')
    expect(current.readyState).toBe(MockWebSocket.OPEN)
  })

  describe('事件帧', () => {
    const frame = (sequence: number, data: unknown, previous?: number) =>
      JSON.stringify({
        method: 'service.event',
        params: { epoch: 'epoch', sequence, ...(previous === undefined ? {} : { previous }), event: { service: 'agent', event: { type: 'syncChanged', data } } },
      })
    const syncOf = () => (rpcStore.peek().snapshot as unknown as { sync?: unknown } | null)?.sync

    test('同一时间片内到达的帧成批应用，监听器按序收到全部帧', async () => {
      const ws = start()
      await ready(ws)
      const seen: number[] = []
      const unsubscribe = subscribeServiceEvents((item) => seen.push(item.sequence))
      ws.onmessage?.({ data: frame(1, 'one') })
      ws.onmessage?.({ data: frame(2, 'two') })
      expect(syncOf()).toBeUndefined()
      expect(seen).toEqual([])
      jest.advanceTimersByTime(16)
      expect(syncOf()).toBe('two')
      expect(seen).toEqual([1, 2])
      unsubscribe()
    })

    test('应答先于其后的事件被消费：此前到达的事件已生效', async () => {
      const ws = start()
      await ready(ws)
      const pending = call<string>('test.read')
      ws.onmessage?.({ data: frame(1, 'before-reply') })
      ws.reply('test.read', 'ok')
      expect(syncOf()).toBe('before-reply')
      expect(await pending).toBe('ok')
    })

    test('合并帧（previous 越过游标）被接受，覆盖起点超过游标则重新同步', async () => {
      const ws = start()
      await ready(ws)
      ws.onmessage?.({ data: frame(9, 'merged', 0) })
      jest.advanceTimersByTime(16)
      expect(syncOf()).toBe('merged')
      expect(rpcStore.peek().connection.phase).toBe('ready')
      ws.onmessage?.({ data: frame(20, 'gap', 15) })
      expect(rpcStore.peek().connection.phase).toBe('syncing')
    })

    test('监听器抛异常只影响自身：其余监听器照常收到帧，状态已应用且不重新同步', async () => {
      const ws = start()
      await ready(ws)
      let errors = 0
      spyOn(console, 'error').mockImplementation(() => {
        errors += 1
      })
      const seen: number[] = []
      const offBroken = subscribeServiceEvents(() => {
        throw new Error('listener bug')
      })
      const offHealthy = subscribeServiceEvents((item) => seen.push(item.sequence))
      ws.onmessage?.({ data: frame(1, 'one') })
      jest.advanceTimersByTime(16)
      expect(seen).toEqual([1])
      expect(syncOf()).toBe('one')
      expect(rpcStore.peek().connection.phase).toBe('ready')
      expect(errors > 0).toBe(true)
      offBroken()
      offHealthy()
    })

    test('应用事件抛异常时游标与状态脱节：重新同步', async () => {
      const ws = start()
      await ready(ws)
      let errors = 0
      spyOn(console, 'error').mockImplementation(() => {
        errors += 1
      })
      const snapshots = ws.sent.filter((item) => item.method === 'system.snapshot').length
      const broken = {
        method: 'service.event',
        params: { epoch: 'epoch', sequence: 1, event: { service: 'agent', event: { type: 'daemon', data: { type: 'tasksChanged', data: null } } } },
      }
      ws.onmessage?.({ data: JSON.stringify(broken) })
      jest.advanceTimersByTime(16)
      expect(errors > 0).toBe(true)
      expect(rpcStore.peek().connection.phase).toBe('syncing')
      expect(ws.sent.filter((item) => item.method === 'system.snapshot')).toHaveLength(snapshots + 1)
    })

    test('快照在途期间缓冲溢出：快照到达后重新拉取，不静默丢帧', async () => {
      const ws = start()
      await hello(ws)
      for (let sequence = 1; sequence <= 65_537; sequence += 1) ws.onmessage?.({ data: frame(sequence, sequence) })
      ws.reply('system.snapshot', snapshot)
      await flush()
      expect(ws.sent.filter((item) => item.method === 'system.snapshot')).toHaveLength(2)
      expect(rpcStore.peek().connection.phase).toBe('syncing')
      expect(syncOf()).toBeUndefined()
      // 第二次快照期间帧量正常：回放后就绪。
      ws.onmessage?.({ data: frame(1, 'replayed') })
      ws.reply('system.snapshot', snapshot)
      await flush()
      expect(rpcStore.peek().connection.phase).toBe('ready')
      expect(syncOf()).toBe('replayed')
    })
  })

  test('4009（订阅者落后）后不立即重连：带抖动的短退避后才重连并重新 snapshot', async () => {
    const ws = start()
    await ready(ws)
    ws.closed(4009, 'event-gap')
    await flush()
    expect(MockWebSocket.instances).toHaveLength(1)
    expect(rpcStore.peek().connection.phase).toBe('reconnecting')
    jest.advanceTimersByTime(100)
    expect(MockWebSocket.instances).toHaveLength(1)
    jest.advanceTimersByTime(3_000)
    expect(MockWebSocket.instances).toHaveLength(2)
  })

  test('连续 4009：退避逐次拉长，上限 3s', async () => {
    let ws = start()
    await ready(ws)
    for (let round = 0; round < 6; round += 1) {
      ws.closed(4009, 'event-gap')
      await flush()
      const before = MockWebSocket.instances.length
      jest.advanceTimersByTime(3_001)
      expect(MockWebSocket.instances).toHaveLength(before + 1)
      ws = MockWebSocket.instances[MockWebSocket.instances.length - 1]!
      await ready(ws)
    }
    // 第 7 次起延迟下限 = 3s × 50%，1s 内不得重连。
    ws.closed(4009, 'event-gap')
    await flush()
    const before = MockWebSocket.instances.length
    jest.advanceTimersByTime(1_000)
    expect(MockWebSocket.instances).toHaveLength(before)
  })
})
