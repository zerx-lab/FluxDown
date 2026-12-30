import { afterEach, beforeEach, describe, expect, test } from 'bun:test'
import { CAPABILITY_AGENT_OPEN_TASK_FILES, CAPABILITY_DAEMON_CREATE_FROM_TORRENT, PROTOCOL_VERSION, rpcStore } from '../../../lib/rpc'
import type { DownloadTaskView } from '../model/task'
import { buildTaskMenu } from './menus'

const view = {
  key: 'l:t1', source: 'local', taskId: 't1', name: 'a.zip', state: 'completed', protocol: 'http',
  fileMissing: false, kind: 'other', url: 'https://e.com/a.zip', originUrl: '', requestMethod: '',
} as unknown as DownloadTaskView
const t = (key: string) => key

describe('buildTaskMenu plugin commands', () => {
  const base = { t, views: [view], showDetail: () => undefined }
  const command = { identity: 'a@x', pluginName: 'Alpha', command: { id: 'send', title: 'Send', palette: false, taskMenu: true } }

  test('plugin group sits right before the delete group', () => {
    const keys = buildTaskMenu({
      ...base,
      pluginCommands: [command],
    }).map((entry) => entry.key)
    const sep = keys.indexOf('sep-plugin')
    expect(sep > 0).toBe(true)
    expect(keys[sep + 1]).toBe('plugin:a@x:send')
    expect(keys[sep + 2]).toBe('sep-delete')
  })

  test('no plugin commands leaves the menu unchanged', () => {
    const keys = buildTaskMenu(base).map((entry) => entry.key)
    expect(keys.includes('sep-plugin')).toBe(false)
    expect(keys.includes('sep-delete')).toBe(true)
  })
})

describe('buildTaskMenu ignore plugin retry', () => {
  const failed = { ...view, state: 'failed', errorMessage: '[插件] yt: boom', groupId: '' } as unknown as DownloadTaskView
  const build = (v: DownloadTaskView) =>
    buildTaskMenu({ t, views: [v], showDetail: () => undefined }).map((entry) => entry.key)

  test('standalone failed plugin task offers ignore-retry', () => {
    expect(build(failed).includes('ignore-plugin-retry')).toBe(true)
  })

  test('task group member with plugin error does not', () => {
    const member = { ...failed, groupId: 'g1' } as unknown as DownloadTaskView
    expect(build(member).includes('ignore-plugin-retry')).toBe(false)
  })
})

describe('buildTaskMenu essential entries', () => {
  const build = (views: DownloadTaskView[], selectAll?: () => void) =>
    buildTaskMenu({ t, views, showDetail: () => undefined, selectAll }).map((entry) => entry.key)
  const bt = (taskId: string, patch: Partial<DownloadTaskView> = {}) =>
    ({ ...view, taskId, key: `l:${taskId}`, protocol: 'bt', state: 'paused', url: 'magnet:?xt=urn:btih:abc', ...patch }) as unknown as DownloadTaskView

  test('single local BT menu stays concise with export-torrent and select-all', () => {
    expect(build([bt('a')], () => undefined)).toEqual([
      'resume',
      'edit-task',
      'copy-magnet',
      'export-torrent',
      'sep-select',
      'select-all',
      'sep-delete',
      'delete',
      'delete-with-files',
      'detail',
    ])
  })

  test('diagnosis only targets one local task, even if a cloud projection has the same id', () => {
    const local = bt('same')
    const remote = bt('same', { source: 'remote', remoteStatus: 'paused' })
    const opened: string[] = []
    const diagnosis = (views: DownloadTaskView[]) => buildTaskMenu({
      t, views, showDetail: () => undefined, diagnose: (id) => opened.push(id),
    }).find((entry) => entry.key === 'diagnose')
    expect(diagnosis([remote])).toBeUndefined()
    expect(diagnosis([local, remote])).toBeUndefined()
    const action = diagnosis([local])
    if (action?.type === 'item') action.onSelect()
    expect(opened).toEqual(['same'])
  })

  test('remote task hides local-only edit and detail entries', () => {
    expect(build([bt('a', { source: 'remote', remoteStatus: 'paused' })])).toEqual([
      'resume',
      'copy-url',
      'sep-delete',
      'delete',
      'delete-with-files',
    ])
  })
})

describe('re-download action', () => {
  const offersRedownload = (...views: DownloadTaskView[]) =>
    buildTaskMenu({ t, views, showDetail: () => undefined }).some((entry) => entry.key === 'redownload')
  const failed = { ...view, taskId: 'failed', state: 'failed' as const, fileMissing: true }

  test('offers re-download for a selection of replayable completed and failed tasks', () => {
    expect(offersRedownload(view, failed)).toBe(true)
  })

  test('hides re-download when any selected task cannot be replayed', () => {
    for (const patch of [
      { source: 'remote' as const },
      { state: 'downloading' as const },
      { url: 'torrent-file://local' },
      { url: 'blob:https://e.com/id' },
      { originUrl: 'data:text/plain,hi' },
      { requestMethod: 'POST' },
    ]) {
      expect(offersRedownload(view, { ...failed, ...patch })).toBe(false)
    }
  })
})

describe('buildTaskMenu seeding labels', () => {
  const label = (views: DownloadTaskView[], key: string) =>
    buildTaskMenu({ t, views, showDetail: () => undefined }).find((entry) => entry.key === key)
  const row = (taskId: string, patch: Partial<DownloadTaskView>) => ({ ...view, taskId, key: `l:${taskId}`, ...patch }) as unknown as DownloadTaskView
  const seeding = row('s', { seedingStatus: 1 })
  const stopped = row('x', { seedingStatus: 4 })
  const paused = row('p', { state: 'paused' })
  const downloading = row('d', { state: 'downloading' })
  const plainDone = row('c', { seedingStatus: 0 })

  test('only stopped seeds resume as "resume seeding"', () => {
    expect(label([stopped], 'resume')).toMatchObject({ label: 'seedingResume' })
    expect(label([stopped, plainDone, seeding], 'resume')).toMatchObject({ label: 'seedingResume' })
    expect(label([stopped, paused], 'resume')).toMatchObject({ label: 'resume' })
    expect(label([paused], 'resume')).toMatchObject({ label: 'resume' })
  })

  test('only live seeds pause as "stop seeding"', () => {
    expect(label([seeding], 'pause')).toMatchObject({ label: 'btSeedStopSeeding' })
    expect(label([seeding, stopped, plainDone], 'pause')).toMatchObject({ label: 'btSeedStopSeeding' })
    expect(label([seeding, downloading], 'pause')).toMatchObject({ label: 'pause' })
  })
})

describe('downloaded torrent action', () => {
  beforeEach(() => {
    rpcStore.update((state) => ({
      ...state,
      hello: {
        role: 'agent', serviceName: 'fluxdown-agent', serviceVersion: '0.1.0',
        protocolVersion: PROTOCOL_VERSION, instanceId: 'test',
        capabilities: [CAPABILITY_AGENT_OPEN_TASK_FILES, CAPABILITY_DAEMON_CREATE_FROM_TORRENT],
      },
    }), true)
  })
  afterEach(() => { rpcStore.reset() })

  const torrent = { ...view, name: 'Film.TORRENT', url: 'https://e.com/Film.TORRENT' }
  const keys = (views: DownloadTaskView[]) => buildTaskMenu({
    t, views, showDetail: () => undefined,
  }).map((entry) => entry.key)

  test('only a single completed ordinary torrent product can start interactive creation', () => {
    expect(keys([torrent]).includes('create-from-torrent')).toBe(true)
    for (const patch of [
      { source: 'remote' as const }, { state: 'downloading' as const },
      { fileMissing: true }, { protocol: 'bt' as const },
      { name: 'Film.torrent.zip' }, { name: 'README' }, { name: 'sub/Film.torrent' },
      { name: 'sub\\Film.torrent' }, { name: 'Film\0.torrent' },
    ]) expect(keys([{ ...torrent, ...patch }]).includes('create-from-torrent')).toBe(false)
    expect(keys([torrent, { ...torrent, taskId: 'second' }]).includes('create-from-torrent')).toBe(false)
  })

  test('torrent import and completion operations coexist', () => {
    const completionActions = ['download-file', 'create-from-torrent', 'open-file', 'reveal-file', 'redownload']
    expect(keys([torrent]).filter((key) => completionActions.includes(key))).toEqual(completionActions)
    const missing = keys([{ ...torrent, fileMissing: true }])
    expect(missing.includes('redownload')).toBe(true)
    expect(missing.includes('create-from-torrent')).toBe(false)
    expect(missing.includes('open-file')).toBe(false)
  })
})
