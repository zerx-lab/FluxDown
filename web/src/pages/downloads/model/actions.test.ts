import { afterEach, beforeEach, describe, expect, jest, spyOn, test } from 'bun:test'
import { canCopyTaskFiles, canOpenTaskFile, canRedownload, canRevealTaskFile, createFromTorrent, isDownloadable, redownloadViews } from './actions'
import type { DownloadTaskView } from './task'
import { CAPABILITY_AGENT_COPY_TASK_FILES, CAPABILITY_AGENT_OPEN_TASK_FILES, CAPABILITY_DAEMON_CREATE_FROM_TORRENT, METHOD, PROTOCOL_VERSION, RpcError, rpc, rpcStore } from '../../../lib/rpc'
import type { AgentSnapshot, ServiceHello } from '../../../lib/rpc'
import { t } from '../../../i18n'
import { transportError } from '../../../lib/rpc/error'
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

for (const { receipt, nameExplicit, success } of [
  { receipt: { ok: true }, nameExplicit: undefined, success: true },
  { receipt: { ok: false }, nameExplicit: undefined, success: false },
  { receipt: false, nameExplicit: false, success: true },
  { receipt: true, nameExplicit: false, success: true },
  { receipt: true, nameExplicit: true, success: true },
  { receipt: true, nameExplicit: undefined, success: true },
]) test(`re-download reads metadata before restart (${JSON.stringify(receipt)}, explicit name: ${nameExplicit})`, async () => {
  const calls: string[] = []
  const browserSource = { pageUrl: 'https://example.test/page', firstUrl: 'https://example.test/redirect' }
  const created: Parameters<typeof rpc.daemon.task.create>[0][] = []
  spyOn(rpc.daemon.task, 'redownloadInfo').mockImplementation(async (params) => {
    calls.push('info')
    expect(params).toEqual({ taskId: 't1' })
    return { browserSource, nameExplicit }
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
    const url = 'https://example.test/report.pdf'
    const dto = { taskId: 't1', url, originUrl: '', fileName: 'report.pdf', saveDir: '/reports' } as NonNullable<DownloadTaskView['dto']>
    expect(await redownloadViews([view({ url, dto })])).toBe(success)
    if (receipt !== true) {
      expect(calls).toEqual(['info', 'restart'])
      return
    }
    expect(calls).toEqual(['info', 'restart', 'create'])
    const [params] = created
    expect(params).toMatchObject({
      request: { url, fileName: 'report.pdf', saveDir: '/reports' },
      freshDownload: true,
      browserSource,
    })
    expect(params.categoryRoute).toBeUndefined()
    expect(params.nameIsHint).toBe(nameExplicit === false ? true : undefined)
  } finally {
    jest.restoreAllMocks()
    for (const item of readToasts()) dismissToast(item.id)
  }
})

test('browser-only artifacts cannot be redownloaded from the host', () => {
  expect(canRedownload(view({ url: 'blob:https://example.test/id' }))).toBe(false)
  expect(canRedownload(view({ url: 'https://example.test/report.pdf', originUrl: 'data:text/plain,hi' }))).toBe(false)
})

test('re-download requires a replayable request even when the file is missing', () => {
  const url = 'https://example.test/report.pdf'
  for (const state of ['completed', 'failed'] as const) {
    for (const fileMissing of [false, true]) {
      expect(canRedownload(view({ url, state, fileMissing }))).toBe(true)
      expect(canRedownload(view({ url, state, fileMissing, requestMethod: 'POST' }))).toBe(false)
    }
  }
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
    ['a client timeout', transportError('request timed out', 'timeout', METHOD.DAEMON_TASK_CREATE_FROM_TORRENT, true)],
    ['a client disconnect', transportError('connection closed', 'unavailable', undefined, true)],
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
    const error = transportError('not connected', 'unavailable', METHOD.DAEMON_TASK_CREATE_FROM_TORRENT)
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
