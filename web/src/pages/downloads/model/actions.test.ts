import { afterEach, beforeEach, describe, expect, jest, spyOn, test } from 'bun:test'
import { canCopyTaskFiles, canOpenTaskFile, canRedownload, canRevealTaskFile, isDownloadable, redownloadViews } from './actions'
import type { DownloadTaskView } from './task'
import { CAPABILITY_AGENT_COPY_TASK_FILES, CAPABILITY_AGENT_OPEN_TASK_FILES, rpc, rpcStore } from '../../../lib/rpc'
import type { ServiceHello } from '../../../lib/rpc'
import { normalizeTask } from '../../../lib/rpc/normalize'

function mockHello(capabilities: string[]): ServiceHello {
  return {
    role: 'agent',
    serviceName: 'fluxdown-agent',
    serviceVersion: '0.1.0',
    protocolVersion: 1,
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

for (const { receipt, nameExplicit, hlsHint, success } of [
  { receipt: { ok: true }, nameExplicit: undefined, hlsHint: undefined, success: true },
  { receipt: { ok: false }, nameExplicit: undefined, hlsHint: undefined, success: false },
  { receipt: false, nameExplicit: false, hlsHint: true, success: true },
  { receipt: true, nameExplicit: false, hlsHint: true, success: true },
  { receipt: true, nameExplicit: true, hlsHint: false, success: true },
  { receipt: true, nameExplicit: undefined, hlsHint: undefined, success: true },
]) test(`re-download reads metadata before restart (${JSON.stringify(receipt)}, explicit name: ${nameExplicit})`, async () => {
  const calls: string[] = []
  const browserSource = { pageUrl: 'https://example.test/page', firstUrl: 'https://example.test/redirect' }
  const created: Parameters<typeof rpc.daemon.task.create>[0][] = []
  spyOn(rpc.daemon.task, 'redownloadInfo').mockImplementation(async (params) => {
    calls.push('info')
    expect(params).toEqual({ taskId: 't1' })
    return { browserSource, nameExplicit, ...(hlsHint !== undefined && { hlsHint }) }
  })
  spyOn(rpc.daemon.task, 'restartFile').mockImplementation(async (params) => {
    calls.push('restart')
    expect(params).toEqual({ taskId: 't1', recreateIfPresent: true })
    return receipt
  })
  spyOn(rpc.daemon.task, 'create').mockImplementation(async (params) => {
    calls.push('create')
    created.push(params)
    return { taskId: 'replacement' }
  })
  try {
    const url = 'https://example.test/play?signature=a%2Fb'
    const originUrl = hlsHint === false ? 'https://example.test/original' : ''
    const dto = { taskId: 't1', url, originUrl, fileName: 'archive.mp4', saveDir: '/reports' } as NonNullable<DownloadTaskView['dto']>
    expect(await redownloadViews([view({ url, dto })])).toBe(success)
    if (receipt !== true) {
      expect(calls).toEqual(['info', 'restart'])
      return
    }
    expect(calls).toEqual(['info', 'restart', 'create'])
    const [params] = created
    expect(params).toMatchObject({
      request: { url: originUrl || url, fileName: 'archive.mp4', saveDir: '/reports' },
      freshDownload: true,
      browserSource,
    })
    expect(params.categoryRoute).toBeUndefined()
    expect(params.hlsHint).toBe(hlsHint === true ? true : undefined)
    expect(params.nameIsHint).toBe(nameExplicit === false ? true : undefined)
  } finally {
    jest.restoreAllMocks()
  })

  for (const { receipt, success } of [
    { receipt: false, success: true },
    { receipt: { ok: true }, success: true },
    { receipt: { ok: false }, success: false },
    { receipt: new Error('restart refused'), success: false },
  ]) {
    const label = receipt instanceof Error ? receipt.message : JSON.stringify(receipt)
    test(`does not recreate after ${label}`, async () => {
      const calls: unknown[] = []
      spyOn(rpc.daemon.task, 'redownloadInfo').mockImplementation(async (params) => {
        calls.push(['info', params])
        return {}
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
      expect(calls).toEqual([
        ['info', { taskId: dto.taskId }],
        ['restart', { taskId: dto.taskId, recreateIfPresent: true }],
      ])
    })
  }

  for (const nameExplicit of [false, true, undefined]) {
    test(`requests a fresh transfer with the original metadata (explicit: ${nameExplicit})`, async () => {
      const calls: unknown[] = []
      const browserSource = { pageUrl: 'https://example.test/page', firstUrl: 'https://example.test/redirect' }
      spyOn(rpc.daemon.task, 'redownloadInfo').mockImplementation(async (params) => {
        calls.push(['info', params])
        return { browserSource, nameExplicit }
      })
      spyOn(rpc.daemon.task, 'restartFile').mockImplementation(async (params) => {
        calls.push(['restart', params])
        return true
      })
      spyOn(rpc.daemon.task, 'create').mockImplementation(async (params) => {
        calls.push(['create', params])
        return { taskId: 'new' }
      })

      expect(await redownloadViews([finished])).toBe(true)
      expect(calls).toEqual([
        ['info', { taskId: dto.taskId }],
        ['restart', { taskId: dto.taskId, recreateIfPresent: true }],
        ['create', {
          freshDownload: true,
          browserSource,
          ...(nameExplicit === false && { nameIsHint: true }),
          request: {
            url: dto.originUrl, fileName: dto.fileName, saveDir: dto.saveDir, queueId: dto.queueId,
            checksum: dto.checksum, referrer: dto.referrer, proxyUrl: dto.proxyUrl,
            ignoreTlsErrors: true, segments: 0, cookies: '', userAgent: '', startPaused: false,
          },
        }],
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
