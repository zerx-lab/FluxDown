import { afterEach, beforeEach, describe, expect, jest, spyOn, test } from 'bun:test'
import { canCopyTaskFiles, canOpenTaskFile, canRedownload, canRevealTaskFile, createFromTorrent, isDownloadable, redownloadViews } from './actions'
import type { DownloadTaskView } from './task'
import { CAPABILITY_AGENT_COPY_TASK_FILES, CAPABILITY_AGENT_OPEN_TASK_FILES, CAPABILITY_DAEMON_CREATE_FROM_TORRENT, METHOD, PROTOCOL_VERSION, RpcError, rpc, rpcStore } from '../../../lib/rpc'
import type { AgentSnapshot, ServiceHello } from '../../../lib/rpc'
import { t } from '../../../i18n'
import { transportError } from '../../../lib/rpc/error'
import { normalizeTask } from '../../../lib/rpc/normalize'
import { dismissToast, readToasts } from '../../../ui/toast'
import { buildTaskMenu } from '../table/menus'

function mockHello(capabilities: string[]): ServiceHello {
  return {
    role: 'agent',
    serviceName: 'fluxdown-agent',
    serviceVersion: '0.1.0',
    protocolVersion: PROTOCOL_VERSION,
    instanceId: 'test',
    capabilities,
  }
}

function view(overrides: Partial<DownloadTaskView> = {}): DownloadTaskView {
  return {
    taskId: 't1',
    source: 'local',
    state: 'completed',
    fileMissing: false,
    requestMethod: '',
    ...overrides,
  } as unknown as DownloadTaskView
}

describe('actions task file permissions', () => {
  afterEach(() => {
    rpcStore.reset()
  })

  describe('无 agent.openTaskFiles 能力时（远程连接或无打开器宿主）', () => {
    beforeEach(() => {
      rpcStore.update((state) => ({ ...state, hello: mockHello([]) }), true)
    })

    test('即便本地已完成且文件存在，canOpenTaskFile 仍返回 false', () => {
      expect(canOpenTaskFile(view({}))).toBe(false)
    })

    test('即便为本地任务，canRevealTaskFile 仍返回 false', () => {
      expect(canRevealTaskFile(view({}))).toBe(false)
      expect(canRevealTaskFile(view({ state: 'downloading' }))).toBe(false)
      expect(canRevealTaskFile(view({ state: 'failed' }))).toBe(false)
    })

    test('未握手/hello 为空时一律返回 false', () => {
      rpcStore.reset()
      expect(canOpenTaskFile(view({}))).toBe(false)
      expect(canRevealTaskFile(view({}))).toBe(false)
    })
  })

  describe('具备 agent.openTaskFiles 能力时（本机来源 / 显式授权）', () => {
    beforeEach(() => {
      rpcStore.update(
        (state) => ({ ...state, hello: mockHello([CAPABILITY_AGENT_OPEN_TASK_FILES]) }),
        true,
      )
    })

    test('canOpenTaskFile：本地已完成且文件存在 → true', () => {
      expect(canOpenTaskFile(view({}))).toBe(true)
    })

    test('canOpenTaskFile：远程任务不可在宿主机打开', () => {
      expect(canOpenTaskFile(view({ source: 'remote' }))).toBe(false)
    })

    test('canOpenTaskFile：下载中 / 失败 / 文件缺失不可打开', () => {
      expect(canOpenTaskFile(view({ state: 'downloading' }))).toBe(false)
      expect(canOpenTaskFile(view({ state: 'failed' }))).toBe(false)
      expect(canOpenTaskFile(view({ fileMissing: true }))).toBe(false)
    })

    test('canRevealTaskFile：本地任务不论状态和文件状态均可定位（对齐 GPUI 定位保存目录/临时文件）', () => {
      expect(canRevealTaskFile(view({}))).toBe(true)
      expect(canRevealTaskFile(view({ state: 'downloading' }))).toBe(true)
      expect(canRevealTaskFile(view({ state: 'failed' }))).toBe(true)
      expect(canRevealTaskFile(view({ fileMissing: true }))).toBe(true)
    })

    test('canRevealTaskFile：远程任务不可定位', () => {
      expect(canRevealTaskFile(view({ source: 'remote' }))).toBe(false)
    })

    test('isDownloadable 独立于连接能力，仅由任务状态决定', () => {
      expect(isDownloadable(view({}))).toBe(true)
      expect(isDownloadable(view({ source: 'remote' }))).toBe(false)
      expect(isDownloadable(view({ fileMissing: true }))).toBe(false)
    })
  })

  describe('复制文件：只看 agent.copyTaskFiles（同机桌面会话），NAS / 远程连接不提供', () => {
    test('只有 openTaskFiles（如本机访问 headless server）时不提供复制文件', () => {
      rpcStore.update((state) => ({ ...state, hello: mockHello([CAPABILITY_AGENT_OPEN_TASK_FILES]) }), true)
      expect(canCopyTaskFiles([view({})])).toBe(false)
    })

    test('具备 copyTaskFiles：多选全部可复制才提供，任一不满足或空选区即隐藏', () => {
      rpcStore.update((state) => ({ ...state, hello: mockHello([CAPABILITY_AGENT_COPY_TASK_FILES]) }), true)
      expect(canCopyTaskFiles([view({}), view({ taskId: 't2' })])).toBe(true)
      expect(canCopyTaskFiles([])).toBe(false)
      expect(canCopyTaskFiles([view({}), view({ taskId: 't2', fileMissing: true })])).toBe(false)
      expect(canCopyTaskFiles([view({}), view({ taskId: 't2', state: 'downloading' })])).toBe(false)
      expect(canCopyTaskFiles([view({}), view({ taskId: 't2', source: 'remote' })])).toBe(false)
    })
  })
})

describe('Re-download', () => {
  const dto = normalizeTask({
    taskId: 'finished', status: 3, createdAt: '1', totalBytes: 42, downloadedBytes: 42,
    url: 'https://cdn.example.test/play?signature=a%2Fb', originUrl: 'https://example.test/download',
    fileName: 'saved.bin', saveDir: '/downloads', queueId: 'q',
    checksum: 'sha256=known', referrer: 'https://example.test/page',
    proxyUrl: 'http://proxy.test', ignoreTlsErrors: true,
  })
  const finished = view({ taskId: dto.taskId, url: dto.url, dto })

  afterEach(() => {
    jest.restoreAllMocks()
    for (const item of readToasts()) dismissToast(item.id)
  })

  test('finished or failed HTTP-FLV tasks block the entire re-download selection before any RPC', async () => {
    const calls: string[] = []
    for (const method of ['redownloadInfo', 'restartFile', 'create'] as const) {
      spyOn(rpc.daemon.task, method).mockImplementation(() => {
        calls.push(method)
        throw new Error(`Unexpected RPC: ${method}`)
      })
    }
    for (const state of ['completed', 'failed'] as const) {
      const recording = view({
        taskId: 'recorded', state, url: dto.url, originUrl: '',
        dto: { ...dto, taskId: 'recorded', status: state === 'completed' ? 3 : 4, recordFlv: true },
      })
      expect(canRedownload(recording)).toBe(false)
      expect(await redownloadViews([recording])).toBe(false)
      expect(await redownloadViews([finished, recording])).toBe(false)
    }
    expect(calls).toEqual([])
  })

  for (const { receipt, success } of [
    { receipt: false, success: true },
    { receipt: { taskId: 'new' }, success: true },
    { receipt: { ok: true }, success: true },
    { receipt: { ok: false }, success: false },
    { receipt: new Error('restart refused'), success: false },
  ]) {
    const label = receipt instanceof Error ? receipt.message : JSON.stringify(receipt)
    test(`does not recreate after ${label}`, async () => {
      const calls: unknown[] = []
      spyOn(rpc.daemon.task, 'redownloadInfo').mockImplementation(async (params) => {
        calls.push(['info', params])
        return { hlsHint: true }
      })
      spyOn(rpc.daemon.task, 'delete').mockImplementation(async () => {
        calls.push('delete')
        return { ok: true }
      })
      spyOn(rpc.daemon.task, 'create').mockImplementation(async () => {
        calls.push('create')
        return { taskId: 'new' }
      })
      spyOn(rpc.daemon.task, 'restartFile').mockImplementation(async (params) => {
        calls.push(['restart', params])
        if (receipt instanceof Error) throw receipt
        return receipt
      })

      expect(await redownloadViews([finished])).toBe(success)
      expect(calls).toMatchObject([
        ['info', { taskId: dto.taskId }],
        ['restart', { taskId: dto.taskId, recreateIfPresent: true, recreate: { request: { url: dto.originUrl } } }],
      ])
    })
  }

  for (const { nameExplicit, hlsHint, originUrl } of [
    { nameExplicit: false, hlsHint: true, originUrl: '' },
    { nameExplicit: true, hlsHint: false, originUrl: dto.originUrl },
    { nameExplicit: undefined, hlsHint: undefined, originUrl: dto.originUrl },
  ]) {
    test(`requests a fresh transfer with the original metadata (explicit: ${nameExplicit}, HLS: ${hlsHint})`, async () => {
      const calls: unknown[] = []
      const browserSource = { pageUrl: 'https://example.test/page', firstUrl: 'https://example.test/redirect' }
      spyOn(rpc.daemon.task, 'redownloadInfo').mockImplementation(async (params) => {
        calls.push(['info', params])
        return { browserSource, nameExplicit, ...(hlsHint !== undefined && { hlsHint }) }
      })
      spyOn(rpc.daemon.task, 'restartFile').mockImplementation(async (params) => {
        calls.push(['restart', params])
        return true
      })
      spyOn(rpc.daemon.task, 'create').mockImplementation(async (params) => {
        calls.push(['create', params])
        return { taskId: 'new' }
      })

      const task = view({ ...finished, originUrl, dto: { ...dto, originUrl } })
      expect(await redownloadViews([task])).toBe(true)
      const recreate = {
        freshDownload: true,
        browserSource,
        ...(hlsHint === true && { hlsHint: true }),
        ...(nameExplicit === false && { nameIsHint: true }),
        request: {
          url: originUrl || dto.url, fileName: dto.fileName, saveDir: dto.saveDir, queueId: dto.queueId,
          checksum: dto.checksum, referrer: dto.referrer, proxyUrl: dto.proxyUrl,
          ignoreTlsErrors: true, segments: 0, cookies: '', userAgent: '', startPaused: false,
        },
      }
      expect(calls).toEqual([
        ['info', { taskId: dto.taskId }],
        ['restart', { taskId: dto.taskId, recreateIfPresent: true, recreate }],
        ['create', recreate],
      ])
    })
  }

  test('rejects browser-only URLs and requests that require the captured body', () => {
    expect(canRedownload(view({ url: 'blob:https://example.test/id' }))).toBe(false)
    const url = 'https://example.test/report.pdf'
    expect(canRedownload(view({ url, originUrl: 'data:text/plain,hi' }))).toBe(false)
    for (const state of ['completed', 'failed'] as const) {
      for (const fileMissing of [false, true]) {
        expect(canRedownload(view({ url, state, fileMissing }))).toBe(true)
        expect(canRedownload(view({ url, state, fileMissing, requestMethod: 'POST' }))).toBe(false)
      }
    }
  })
})

describe('create from a completed torrent', () => {
  const torrent = view({ name: 'report.torrent', protocol: 'http', url: 'https://e.com/report.torrent', originUrl: '' })
  const buildMenu = () => buildTaskMenu({
    t, views: [torrent], showDetail: () => undefined,
  })

  beforeEach(() => {
    rpcStore.update((state) => ({
      ...state, hello: mockHello([CAPABILITY_DAEMON_CREATE_FROM_TORRENT]),
    }), true)
  })

  afterEach(() => {
    jest.restoreAllMocks()
    rpcStore.reset()
    for (const item of readToasts()) dismissToast(item.id)
  })

  const uncertainReplies = [
    ['a client timeout', transportError('request timed out', 'timeout', 'receiptLost', METHOD.DAEMON_TASK_CREATE_FROM_TORRENT)],
    ['a client disconnect', transportError('connection closed', 'unavailable', 'receiptLost')],
    ['a reply lost by the agent', new RpcError({
      code: -32000,
      message: 'daemon disconnected',
      data: { code: 'unavailable', reason: 'rpcReplyLost', retryable: true },
    })],
  ] as const

  for (const [description, error] of uncertainReplies) {
    test(`warns that an import may have been added and does not resubmit after ${description}`, async () => {
      let submissions = 0
      spyOn(rpc.daemon.task, 'createFromTorrent').mockImplementation(async () => {
        submissions++
        throw error
      })
      await createFromTorrent(torrent)
      expect(submissions).toBe(1)
      expect(readToasts()).toMatchObject([{ kind: 'warning', text: t('torrentImportUnconfirmed') }])
    })
  }

  test('a request rejected before sending does not report an uncertain import', async () => {
    const error = transportError('not connected', 'unavailable', 'notSent', METHOD.DAEMON_TASK_CREATE_FROM_TORRENT)
    spyOn(rpc.daemon.task, 'createFromTorrent').mockImplementation(async () => { throw error })

    await createFromTorrent(torrent)

    expect(readToasts()).toMatchObject([{ kind: 'error' }])
    expect(readToasts()[0]?.text).not.toBe(t('torrentImportUnconfirmed'))
  })

  test('same-protocol hosts without the capability hide import and reject a stale menu click', () => {
    const entry = buildMenu().find((item) => item.key === 'create-from-torrent')
    if (entry?.type !== 'item') throw new Error('The capable host should offer torrent import')
    let submissions = 0
    spyOn(rpc.daemon.task, 'createFromTorrent').mockImplementation(async () => {
      submissions++
      return { taskId: 'new-import' }
    })

    rpcStore.update((state) => ({ ...state, hello: mockHello([]) }), true)

    expect(buildMenu().some((item) => item.key === 'create-from-torrent')).toBe(false)
    entry.onSelect()
    expect(submissions).toBe(0)
  })

  test('disabling BitTorrent hides import and blocks a click from an already-open menu', () => {
    const importEntry = buildMenu().find((entry) => entry.key === 'create-from-torrent')
    if (importEntry?.type !== 'item') throw new Error('Torrent import was missing before BitTorrent was disabled')
    let submissions = 0
    spyOn(rpc.daemon.task, 'createFromTorrent').mockImplementation(async () => {
      submissions++
      return { taskId: 'new-import' }
    })
    const snapshot = { daemon: { config: { revision: 2, values: { bt_enabled: 'false' } } } } as unknown as AgentSnapshot
    rpcStore.update((state) => ({ ...state, snapshot }), true)

    const keys = buildMenu().map((entry) => entry.key)
    expect(keys.includes('create-from-torrent')).toBe(false)
    expect(keys.includes('download-file')).toBe(true)
    importEntry.onSelect()
    expect(submissions).toBe(0)
  })

  test('keeps the daemon rejection and its details when the torrent artifact is invalid', async () => {
    const message = 'the torrent artifact is not a bounded regular file'
    spyOn(rpc.daemon.task, 'createFromTorrent').mockImplementation(async () => {
      throw new RpcError({ code: -32000, message, data: { code: 'invalidArgument', retryable: false } })
    })
    await createFromTorrent(torrent)
    expect(readToasts()).toMatchObject([{ kind: 'error', text: `${t('localServiceInvalidArgument')}: ${message}` }])
  })
})
