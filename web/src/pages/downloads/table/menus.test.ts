import { Circle, CircleDot, Square, SquareCheck } from 'lucide-react'
import { describe, expect, test } from 'bun:test'
import type { DownloadTaskView } from '../model/task'
import { buildTaskMenu } from './menus'

const view = { key: 'l:t1', source: 'local', taskId: 't1', name: 'a.zip', state: 'completed', protocol: 'http', fileMissing: false, isDirectory: false, kind: 'other', url: 'https://e.com/a.zip', originUrl: '' } as unknown as DownloadTaskView
const t = (key: string) => key

describe('buildTaskMenu plugin commands', () => {
  const base = { t, views: [view], queues: [], queueName: (id: string) => id, showDetail: () => undefined }
  const command = { identity: 'a@x', pluginName: 'Alpha', command: { id: 'send', title: 'Send', palette: false, taskMenu: true } }

  test('plugin group sits between the selection group and the delete group', () => {
    const keys = buildTaskMenu({
      ...base,
      pluginCommands: [command],
      selection: { multiSelect: false, enterMultiSelect: () => undefined, selectAll: () => undefined },
    }).map((entry) => entry.key)
    const select = keys.indexOf('select-all')
    const sep = keys.indexOf('sep-plugin')
    expect(select > -1).toBe(true)
    expect(sep).toBe(select + 1)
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
    buildTaskMenu({ t, views: [v], queues: [], queueName: (id: string) => id, showDetail: () => undefined }).map((entry) => entry.key)

  test('standalone failed plugin task offers ignore-retry', () => {
    expect(build(failed).includes('ignore-plugin-retry')).toBe(true)
  })

  test('task group member with plugin error does not', () => {
    const member = { ...failed, groupId: 'g1' } as unknown as DownloadTaskView
    expect(build(member).includes('ignore-plugin-retry')).toBe(false)
  })
})

describe('buildTaskMenu piece picking', () => {
  const build = (views: DownloadTaskView[]) =>
    buildTaskMenu({ t, views, queues: [], queueName: (id: string) => id, showDetail: () => undefined })
  const bt = (taskId: string, patch: Partial<DownloadTaskView> = {}) =>
    ({ ...view, taskId, key: `l:${taskId}`, state: 'downloading', url: 'magnet:?xt=urn:btih:abc', btSequential: false, btFirstLastPiecesFirst: false, ...patch }) as unknown as DownloadTaskView

  test('incomplete local BT nests order radios and the ends checkbox', () => {
    const entries = build([bt('a', { btSequential: true, btFirstLastPiecesFirst: true }), bt('b', { btSequential: true })])
    const keys = entries.map((entry) => entry.key)
    const picking = keys.indexOf('btPiecePicking')
    expect(picking >= 0).toBe(true)
    // 与 GPUI `context_menu_items` 同序：选片 → 强制重新校验 → 超级做种（多选无「移动到」「任务限速」）→ 复制链接。
    expect(keys.slice(picking, picking + 4)).toEqual(['btPiecePicking', 'btForceRecheck', 'btSuperSeeding', 'copy-url'])
    const sub = entries[picking]
    expect(sub?.type).toBe('sub')
    if (sub?.type !== 'sub') return
    expect(sub.label).toBe('btPiecePicking')
    expect(sub.entries.map((entry) => entry.key)).toEqual(['btRarestFirst', 'btSequential', 'btFirstLastPiecesFirst'])
    const [rarest, sequential, ends] = sub.entries
    expect(rarest?.type).toBe('item')
    expect(sequential?.type).toBe('item')
    expect(ends?.type).toBe('item')
    if (rarest?.type === 'item') expect(rarest.icon).toBe(Circle)
    if (sequential?.type === 'item') expect(sequential.icon).toBe(CircleDot)
    if (ends?.type === 'item') expect(ends.icon).toBe(Square)
  })

  test('default order selects rarest; mixed order selects neither radio', () => {
    const allOff = build([bt('a'), bt('b')])
    const offSub = allOff.find((entry) => entry.key === 'btPiecePicking')
    if (offSub?.type !== 'sub') throw new Error('missing piece picking')
    const [rarest, sequential] = offSub.entries
    if (rarest?.type === 'item') expect(rarest.icon).toBe(CircleDot)
    if (sequential?.type === 'item') expect(sequential.icon).toBe(Circle)
    const mixed = build([bt('a', { btSequential: true }), bt('b')])
    const mixedSub = mixed.find((entry) => entry.key === 'btPiecePicking')
    if (mixedSub?.type !== 'sub') throw new Error('missing piece picking')
    expect(mixedSub.entries.filter((entry) => entry.type === 'item').slice(0, 2).map((entry) => entry.icon)).toEqual([Circle, Circle])
    const checked = build([bt('a', { btFirstLastPiecesFirst: true }), bt('b', { btFirstLastPiecesFirst: true })])
    const checkedSub = checked.find((entry) => entry.key === 'btPiecePicking')
    if (checkedSub?.type !== 'sub') throw new Error('missing piece picking')
    const endsOn = checkedSub.entries[2]
    if (endsOn?.type === 'item') expect(endsOn.icon).toBe(SquareCheck)
  })

  test('completed, remote, or mixed selection hides piece picking', () => {
    expect(build([bt('a', { state: 'completed' })]).some((entry) => entry.key === 'btPiecePicking')).toBe(false)
    expect(build([bt('a', { source: 'remote' })]).some((entry) => entry.key === 'btPiecePicking')).toBe(false)
    expect(build([bt('a'), { ...view, state: 'paused' } as unknown as DownloadTaskView]).some((entry) => entry.key === 'btPiecePicking')).toBe(false)
  })
})

describe('buildTaskMenu BT operations', () => {
  const build = (views: DownloadTaskView[]) =>
    buildTaskMenu({ t, views, queues: [], queueName: (id: string) => id, showDetail: () => undefined })
  const bt = (taskId: string, patch: Partial<DownloadTaskView> = {}) =>
    ({ ...view, taskId, key: `l:${taskId}`, state: 'downloading', url: 'magnet:?xt=urn:btih:abc', btSequential: false, btFirstLastPiecesFirst: false, btSuperSeeding: false, ...patch }) as unknown as DownloadTaskView
  const keys = (views: DownloadTaskView[]) => build(views).map((entry) => entry.key)

  test('single unfinished BT offers recheck, move, limits, web seed and super seeding in GPUI order', () => {
    const all = keys([bt('a')])
    const at = all.indexOf('btForceRecheck')
    expect(at > all.indexOf('btPiecePicking')).toBe(true)
    expect(all.slice(at, at + 5)).toEqual(['btForceRecheck', 'btMoveStorage', 'btTaskLimits', 'btAddWebSeed', 'btSuperSeeding'])
  })

  test('completed BT: no recheck, still move / limits / web seed / super seeding', () => {
    const all = keys([bt('a', { state: 'completed' })])
    expect(all.includes('btForceRecheck')).toBe(false)
    for (const key of ['btMoveStorage', 'btTaskLimits', 'btAddWebSeed', 'btSuperSeeding']) expect(all.includes(key)).toBe(true)
  })

  test('super seeding check reflects all-on; mixed shows unchecked', () => {
    const entry = (views: DownloadTaskView[]) => build(views).find((item) => item.key === 'btSuperSeeding')
    const on = entry([bt('a', { btSuperSeeding: true }), bt('b', { btSuperSeeding: true })])
    expect(on?.type === 'check' && on.checked).toBe(true)
    const mixed = entry([bt('a', { btSuperSeeding: true }), bt('b')])
    expect(mixed?.type === 'check' && mixed.checked).toBe(false)
  })

  test('HTTP, remote or mixed selections hide BT operations', () => {
    for (const views of [[view], [bt('a', { source: 'remote' })], [bt('a'), view]]) {
      const all = keys(views)
      for (const key of ['btForceRecheck', 'btTaskLimits', 'btAddWebSeed', 'btSuperSeeding']) expect(all.includes(key)).toBe(false)
    }
  })

  test('multi-select of local torrents hides the single-task web seed action', () => {
    expect(keys([bt('a'), bt('b')]).includes('btAddWebSeed')).toBe(false)
  })

  test('move is offered for any single local task, never for remote or multi-select', () => {
    for (const views of [[view], [{ ...view, state: 'completed', url: 'ed2k://|file|a.iso|1|h|/' } as DownloadTaskView]]) {
      expect(keys(views).includes('btMoveStorage')).toBe(true)
    }
    for (const views of [[bt('a', { source: 'remote' })], [bt('a'), view]]) {
      expect(keys(views).includes('btMoveStorage')).toBe(false)
    }
  })
})

describe('buildTaskMenu seeding labels', () => {
  const label = (views: DownloadTaskView[], key: string) =>
    buildTaskMenu({ t, views, queues: [], queueName: (id: string) => id, showDetail: () => undefined }).find((entry) => entry.key === key)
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
  const torrent = { ...view, name: 'Film.TORRENT', isDirectory: false }
  const keys = (views: DownloadTaskView[]) => buildTaskMenu({
    t, views, queues: [], queueName: (id: string) => id, showDetail: () => undefined,
  }).map((entry) => entry.key)

  test('only a single completed ordinary torrent product can start interactive creation', () => {
    expect(keys([torrent]).includes('create-from-torrent')).toBe(true)
    for (const patch of [
      { source: 'remote' as const }, { state: 'downloading' as const },
      { fileMissing: true }, { isDirectory: true }, { protocol: 'bt' as const },
      { name: 'Film.torrent.zip' }, { name: 'README' },
    ]) expect(keys([{ ...torrent, ...patch }]).includes('create-from-torrent')).toBe(false)
    expect(keys([torrent, { ...torrent, taskId: 'second' }]).includes('create-from-torrent')).toBe(false)
  })
})
