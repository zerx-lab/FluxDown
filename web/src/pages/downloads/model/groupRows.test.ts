import { describe, expect, test } from 'bun:test'
import type { GroupDto, TaskDto } from '../../../lib/rpc'
import { CategoryIndex, builtinDefaults } from './categories'
import { SELECTION_ALL } from './filters'
import { buildVisibleRows, contentBucket, dirCollapseKey, dominantCategory, directoryView, groupsMatchingQuery, keysInVisualSpan, selectGroupOnClick, selectedTaskViewsInOrder } from './groupRows'
import type { BucketInfo, GroupFolderRow, VisibleRow, VisibleRowsInput } from './groupRows'
import { RowEngine } from './rowEngine'
import type { TaskRow } from './rowEngine'
import { buildLocalView, buildRemoteView } from './task'
import type { DownloadTaskView } from './task'
import { compareViews } from './viewPrefs'

const NONE: ReadonlySet<string> = new Set()

function dto(id: string, patch: Partial<TaskDto> = {}): TaskDto {
  return {
    taskId: id,
    url: `https://example.com/${id}`,
    fileName: `${id}.bin`,
    saveDir: '/d',
    status: 3,
    downloadedBytes: 0,
    totalBytes: 0,
    errorMessage: '',
    createdAt: '100',
    completedAt: '',
    proxyUrl: '',
    queueId: 'main',
    checksum: '',
    referrer: '',
    groupId: '',
    originUrl: '',
    fileMissing: false,
    seedingStatus: 0,
    uploadedBytes: 0,
    queueOrder: 0,
    ...patch,
  } as unknown as TaskDto
}

const row = (id: string, patch: Partial<TaskDto> = {}): TaskRow => ({
  type: 'task',
  key: `l:${id}`,
  view: buildLocalView(dto(id, patch), null, false, null, undefined, true),
})

const group = (id: string, patch: Partial<GroupDto> = {}): GroupDto => ({
  groupId: id,
  name: id,
  sourceUrl: '',
  saveDir: '/d/pack',
  createdAt: '100',
  ...patch,
})

const nameAsc = (left: DownloadTaskView, right: DownloadTaskView) => compareViews({ sort_key: 'name', sort_dir: 'asc' }, left, right)

function build(rows: TaskRow[], groups: GroupDto[], patch: Partial<VisibleRowsInput> = {}) {
  return buildVisibleRows({
    rows,
    groups,
    compare: nameAsc,
    bucketOf: null,
    collapsedBuckets: NONE,
    expanded: NONE,
    dirCollapsed: NONE,
    searching: false,
    ...patch,
  })
}

const describeRow = (item: VisibleRow): string => {
  switch (item.type) {
    case 'task':
      return item.key
    case 'member':
      return `${item.depth}:${item.key}`
    case 'group':
      return item.key
    case 'dir':
      return `dir:${item.path}`
    case 'bucket':
      return `# ${item.label}`
    case 'directory':
      return `directory:${item.key}`
  }
}

const keys = (rows: readonly VisibleRow[]) => rows.map(describeRow)

declare const Bun: { file(path: URL): { json(): Promise<unknown> } }

test('content grouping recognises the same series titles as desktop', async () => {
  // Read the shared fixture only at test time: the Docker Web build does not include crates/.
  const cases = (await Bun.file(new URL('../../../../../crates/downloads/tests/fixtures/series_title_cases.json', import.meta.url)).json()) as [string, string | null][]
  for (const [fileName, title] of cases) {
    expect(contentBucket(row(fileName, { fileName }).view)?.label ?? null).toBe(title)
  }
})

test('content grouping collapses recognized episodes independently of save directories', () => {
  const rows = [
    row('one', { fileName: '节目.S01E01.mp4' }),
    row('two', { fileName: '[字幕组] 节目 S02E103.mp4', saveDir: '/elsewhere' }),
    row('movie', { fileName: 'Movie.mp4' }),
    row('other', { fileName: 'Other.S01E02.mp4' }),
    row('lookalike', { fileName: 'Document AAS01E02.mp4' }),
  ]
  const bucketOf: VisibleRowsInput['bucketOf'] = (view, members) => members === null ? contentBucket(view) : null
  expect(keys(build(rows, [], { bucketOf }).rows)).toEqual([
    '# Other', 'l:other', '# 节目', 'l:one', 'l:two', 'l:movie', 'l:lookalike',
  ])
  const collapsed = build(rows, [], { bucketOf, collapsedBuckets: new Set(['content:local:节目']) })
  expect(collapsed.sequence()).toEqual(['l:other', 'l:movie', 'l:lookalike'])
})

describe('directory row integration', () => {
  test('directory headings wrap top-level tasks and collapse descendants without changing item identity', () => {
    const visible = build([row('b', { saveDir: '/d/B' }), row('a', { saveDir: '/d/A' })], [])
    const items = [
      { path: '/d/B', root: '/d', scope: '', scope_label: '', count: 1 },
      { path: '/d/A', root: '/d', scope: '', scope_label: '', count: 1 },
    ]
    const view = directoryView(visible, items, NONE)
    const expanded = view.rows
    expect(view.sequence()).toEqual(['l:a', 'l:b'])
    const headers = expanded.filter((item) => item.type === 'directory')
    expect(headers.map((item) => item.type === 'directory' ? item.path : '')).toEqual(['/d', '/d/A', '/d/B'])
    expect(expanded.filter((item) => item.type === 'task').map((item) => item.key)).toEqual(['l:a', 'l:b'])
    const b = headers.find((item) => item.type === 'directory' && item.path === '/d/B')
    if (!b) throw new Error('missing B')
    const onlyA = directoryView(visible, items, new Set([b.key]))
    expect(onlyA.visibleCount).toBe(1)
    expect(onlyA.sequence()).toEqual(['l:a'])
    const source = visible.rows.find((item) => item.type === 'task' && item.key === 'l:a')
    if (!source || source.type !== 'task') throw new Error('missing source task')
    source.view = { ...source.view, downloadedBytes: 42 }
    const displayed = expanded.find((item) => item.type === 'task' && item.key === source.key)
    if (!displayed || displayed.type !== 'task') throw new Error('missing displayed task')
    expect(displayed.view.downloadedBytes).toBe(42)
    const header = headers[0]
    if (!header || header.type !== 'directory') throw new Error('missing directory header')
    const collapsed = directoryView(visible, items, new Set([header.key]))
    expect(collapsed.rows).toEqual([{ ...header, collapsed: true }])
    expect(collapsed.visibleCount).toBe(0)
    expect(collapsed.sequence()).toEqual([])
  })

  test('Shift follows directory order through a whole group, including during search', () => {
    const tasks = [
      row('root', { groupId: 'g', saveDir: '/d/B' }),
      row('deep', { groupId: 'g', saveDir: '/d/B/sub' }),
      row('c', { saveDir: '/d/C' }),
      row('z', { saveDir: '/d/A' }),
    ]
    const groups = [group('g', { name: 'a', saveDir: '/d/B' })]
    for (const searching of [false, true]) {
      const built = build(tasks, groups, { searching })
      const items = built.rows.flatMap((item) => {
        if (item.type !== 'task' && item.type !== 'group') return []
        const path = item.type === 'task' ? item.view.saveDir : item.group.saveDir
        return [{ path, root: '/d', scope: '', scope_label: '', count: item.type === 'task' ? 1 : item.members.length }]
      })
      const view = directoryView(built, items, NONE)
      expect(view.visibleCount).toBe(4)
      expect(view.sequence()).toEqual(['l:z', 'l:root', 'l:deep', 'l:c'])
      const folder = view.folders.get('g')
      if (!folder) throw new Error('missing group')
      expect(folder.expanded).toBe(searching)
      const result = selectGroupOnClick(
        { selected: new Set(['l:z']), anchor: 'l:z', multiSelect: false },
        'g', folder.orderedKeys(), view.sequence(), { shift: true, secondary: false },
      )
      expect([...result.selected]).toEqual(['l:z', 'l:root', 'l:deep'])
    }
  })
})

describe('merge position', () => {
  test('group proxy lands at the partition point of the top-level order; orphan / remote stay top-level', () => {
    const remote = buildRemoteView({ id: 'r1', fileName: 'b.bin', url: 'https://e.com/b', status: 'completed', toDevice: 'x', downloadedBytes: 0, speed: 0, createdAt: '1' } as never)
    // 引擎顺序（名称升序）：a.bin b.bin(远程) c.bin m1.bin(组成员) orphan.bin z.bin。
    const rows: TaskRow[] = [
      row('a'),
      { type: 'task', key: remote.key, view: remote },
      row('c'),
      row('m1', { groupId: 'pack', fileName: 'm1.bin' }),
      row('orphan', { groupId: 'missing' }),
      row('z'),
    ]
    const built = build(rows, [group('pack', { name: 'm' })])
    // 代理名 "m" 排在 c.bin 之后、orphan.bin 之前；孤儿 groupId 与远程任务留在顶层。
    expect(keys(built.rows)).toEqual(['l:a', 'r:r1', 'l:c', 'g:pack', 'l:orphan', 'l:z'])
    const selected = selectGroupOnClick(
      { selected: new Set(['l:z', remote.key]), anchor: remote.key, multiSelect: true },
      'pack', ['l:m1'], built.sequence(), { secondary: true, shift: false },
    ).selected
    expect(selectedTaskViewsInOrder(built.rows, rows, selected).map((view) => view.key))
      .toEqual([remote.key, 'l:m1', 'l:z'])
    const reversed = [...rows].reverse()
    const reordered = build(reversed, [group('pack', { name: 'm' })], { compare: (a, b) => nameAsc(b, a) })
    expect(selectedTaskViewsInOrder(reordered.rows, reversed, selected).map((view) => view.key))
      .toEqual(['l:z', 'l:m1', remote.key])
    expect(built.visibleCount).toBe(6)
  })

  test('several groups merge in proxy order with a monotone cursor', () => {
    const rows = [row('b'), row('x'), row('g1m', { groupId: 'g1' }), row('g2m', { groupId: 'g2' })]
    const built = build(rows, [group('g1', { name: 'a' }), group('g2', { name: 'y' })])
    expect(keys(built.rows)).toEqual(['g:g1', 'l:b', 'l:x', 'g:g2'])
  })
})

describe('filtered aggregates and search', () => {
  test('group rows only carry the members that passed the filter', () => {
    const built = build([row('a1', { groupId: 'g', status: 1, totalBytes: 100, downloadedBytes: 50 })], [group('g')])
    const folder = built.rows.find((item): item is GroupFolderRow => item.type === 'group')
    expect(folder?.members.map((member) => member.key)).toEqual(['l:a1'])
    expect(built.visibleCount).toBe(1)
  })

  test('groups matching the query are collected by lower-cased display name', () => {
    const groups = [group('g1', { name: 'Season One' }), group('g2', { name: '', saveDir: '/d/Season Two' }), group('g3', { name: 'Other' })]
    expect([...groupsMatchingQuery(groups, 'season')]).toEqual(['g1', 'g2'])
    expect(groupsMatchingQuery(groups, '').size).toBe(0)
  })

  test('engine keeps members of a matching group even when the task itself misses the query', () => {
    const engine = new RowEngine()
    const input = {
      tasks: [dto('t1', { groupId: 'g1' }), dto('t2', { groupId: 'g2' })],
      speeds: {},
      uploads: {},
      boostedId: null,
      queuePositions: [],
      runtimes: {},
      connected: true,
      remote: [],
      selection: SELECTION_ALL,
      query: 'zzz',
      groupMatches: new Set(['g1']),
      categories: new CategoryIndex(builtinDefaults()),
      sortKey: 'name' as const,
      sortDir: 'asc' as const,
    }
    const snapshot = engine.update(input, { now: 0, lastPointerAt: Number.NEGATIVE_INFINITY, menuOpen: false, force: true })
    expect(snapshot.rows.map((item) => item.key)).toEqual(['l:t1'])
  })

  test('searching forces every group open', () => {
    const rows = [row('m1', { groupId: 'g' })]
    expect(keys(build(rows, [group('g')]).rows)).toEqual(['g:g'])
    expect(keys(build(rows, [group('g')], { searching: true }).rows)).toEqual(['g:g', '1:l:m1'])
  })
})

describe('expansion and selection sequence', () => {
  const rows = [
    row('root', { groupId: 'g', saveDir: '/d/pack', fileName: 'root.bin' }),
    row('deep', { groupId: 'g', saveDir: '/d/pack/sub', fileName: 'deep.bin' }),
    row('solo'),
  ]
  const groups = [group('g', { name: 'a' })]

  test('collapsed group expands to its members in flatten order inside the sequence', () => {
    const built = build(rows, groups)
    expect(keys(built.rows)).toEqual(['g:g', 'l:solo'])
    expect(built.sequence()).toEqual(['l:root', 'l:deep', 'l:solo'])
    expect(built.visibleCount).toBe(3)
  })

  test('expanded group lists root members then directory rows; collapsed directories hide their members', () => {
    const open = build(rows, groups, { expanded: new Set(['g']) })
    expect(keys(open.rows)).toEqual(['g:g', '1:l:root', 'dir:sub', '2:l:deep', 'l:solo'])
    expect(open.sequence()).toEqual(['l:root', 'l:deep', 'l:solo'])
    const folded = build(rows, groups, { expanded: new Set(['g']), dirCollapsed: new Set([dirCollapseKey('g', 'sub')]) })
    expect(keys(folded.rows)).toEqual(['g:g', '1:l:root', 'dir:sub', 'l:solo'])
    expect(folded.sequence()).toEqual(['l:root', 'l:solo'])
    expect(folded.visibleCount).toBe(2)
  })

  test('Shift across groups ends on the last visible member, without selecting a folded subtree', () => {
    const grouped = build([
      row('start', { groupId: 'first', saveDir: '/d/first' }),
      row('middle'),
      ...rows.slice(0, 2),
    ], [group('first', { name: 'a', saveDir: '/d/first' }), group('g', { name: 'z' })], {
      expanded: new Set(['g']),
      dirCollapsed: new Set([dirCollapseKey('g', 'sub')]),
    })
    const first = grouped.folders.get('first')
    const target = grouped.folders.get('g')
    if (!first || !target) throw new Error('missing groups')
    const sequence = grouped.sequence()
    expect(sequence).toEqual(['l:start', 'l:middle', 'l:root'])
    const start = selectGroupOnClick(
      { selected: NONE, anchor: null, multiSelect: false },
      'first', first.orderedKeys(), sequence, { shift: false, secondary: false },
    )
    const range = selectGroupOnClick(start, 'g', target.orderedKeys(), sequence, { shift: true, secondary: false })
    expect([...range.selected]).toEqual(['l:start', 'l:middle', 'l:root'])
    expect(range.anchor).toBe('l:root')
    const unanchored = selectGroupOnClick(
      { selected: NONE, anchor: null, multiSelect: false },
      'g', target.orderedKeys(), sequence, { shift: true, secondary: false },
    )
    expect([...unanchored.selected]).toEqual(['l:root'])
    expect(unanchored.anchor).toBe('l:root')
    for (const secondary of [false, true]) {
      const whole = selectGroupOnClick(start, 'g', target.orderedKeys(), sequence, { shift: false, secondary })
      expect(whole.selected.has('l:deep')).toBe(true)
      expect(whole.anchor).toBe('l:root')
      const reverse = selectGroupOnClick(whole, 'first', first.orderedKeys(), sequence, { shift: true, secondary: false })
      expect([...reverse.selected]).toEqual(['l:start', 'l:middle', 'l:root'])
    }
  })

  test('Shift to a fully hidden group retains the current selection and anchor', () => {
    const built = build(rows.slice(1), groups, {
      expanded: new Set(['g']),
      dirCollapsed: new Set([dirCollapseKey('g', 'sub')]),
    })
    const target = built.folders.get('g')
    if (!target) throw new Error('missing group')
    expect(built.sequence()).toEqual(['l:solo'])
    const state = { selected: new Set(['l:solo']), anchor: 'l:solo', multiSelect: true }
    const result = selectGroupOnClick(state, 'g', target.orderedKeys(), built.sequence(), { shift: true, secondary: false })
    expect([...result.selected]).toEqual(['l:solo'])
    expect(result.anchor).toBe('l:solo')
    expect(result.multiSelect).toBe(true)
  })

  test('members of a collapsed bucket are not part of the sequence', () => {
    const bucketOf = (view: DownloadTaskView): BucketInfo => ({ key: `b:${view.groupId === '' ? 'single' : 'group'}`, label: view.groupId === '' ? 'single' : 'group', order: view.groupId === '' ? 1 : 0 })
    const built = build(rows, groups, { bucketOf, collapsedBuckets: new Set(['b:group']) })
    expect(keys(built.rows)).toEqual(['# group', '# single', 'l:solo'])
    expect(built.rows[0]).toMatchObject({ count: 2, collapsed: true })
    expect(built.sequence()).toEqual(['l:solo'])
    expect(selectedTaskViewsInOrder(built.rows, rows, new Set(['l:solo', 'l:deep'])).map((view) => view.key))
      .toEqual(['l:solo', 'l:deep'])
  })

  test('type buckets can use the dominant member category for a group', () => {
    const bucketOf = (view: DownloadTaskView, members: readonly DownloadTaskView[] | null): BucketInfo => {
      const id = members === null ? view.kind : (dominantCategory(members, (member) => member.kind, () => 0) ?? view.kind)
      return { key: `type:${id}`, label: id, order: 0 }
    }
    const typed = [
      row('v1', { groupId: 'g', fileName: 'a.mp4' }),
      row('v2', { groupId: 'g', fileName: 'b.mkv' }),
      row('d1', { groupId: 'g', fileName: 'c.pdf' }),
    ]
    const built = build(typed, groups, { bucketOf })
    expect(keys(built.rows)).toEqual(['# video', 'g:g'])
    expect(built.rows[0]).toMatchObject({ count: 3 })
  })
})

describe('dominant category', () => {
  const view = (kind: string, sizeBytes: number) => ({ kind, sizeBytes }) as unknown as DownloadTaskView
  const order = (id: string) => ['video', 'audio', 'doc'].indexOf(id)

  test('most members wins', () => {
    expect(dominantCategory([view('audio', 1), view('video', 1), view('audio', 1)], (m) => m.kind, order)).toBe('audio')
  })
  test('a tie goes to the larger byte total, then to the earlier rule', () => {
    expect(dominantCategory([view('audio', 5), view('video', 9)], (m) => m.kind, order)).toBe('video')
    expect(dominantCategory([view('audio', 5), view('video', 5)], (m) => m.kind, order)).toBe('video')
    expect(dominantCategory([view('doc', 5), view('audio', 5)], (m) => m.kind, order)).toBe('audio')
  })
  test('no members', () => {
    expect(dominantCategory([], (m) => m.kind, order)).toBeNull()
  })
})

describe('group click selection', () => {
  const members = ['l:a', 'l:b']
  const sequence = ['l:x', 'l:a', 'l:b', 'l:y']
  const state = (selected: string[], anchor: string | null = null, multiSelect = false) => ({ selected: new Set(selected), multiSelect, anchor })

  test('plain click selects the members, leaves multi-select, anchors at the last member and focuses the group', () => {
    const result = selectGroupOnClick(state(['l:x'], 'l:x', true), 'g', members, sequence, { shift: false, secondary: false })
    expect([...result.selected]).toEqual(members)
    expect(result).toMatchObject({ multiSelect: false, anchor: 'l:b', focusedGroup: 'g' })
  })

  test('secondary click adds all members, or removes them when already fully selected', () => {
    const add = selectGroupOnClick(state(['l:x', 'l:a']), 'g', members, sequence, { shift: false, secondary: true })
    expect([...add.selected].sort()).toEqual(['l:a', 'l:b', 'l:x'])
    expect(add).toMatchObject({ multiSelect: true, focusedGroup: null })
    const remove = selectGroupOnClick(state(['l:x', 'l:a', 'l:b']), 'g', members, sequence, { shift: false, secondary: true })
    expect([...remove.selected]).toEqual(['l:x'])
  })

  test('drag span keeps tasks in row order and expands a group row inside the span', () => {
    const group = {
      type: 'group',
      orderedKeys: () => ['l:a', 'l:b'],
    } as unknown as GroupFolderRow
    const rows: VisibleRow[] = [
      { type: 'task', key: 'l:x', view: {} as DownloadTaskView },
      { type: 'bucket', key: 's', label: 'S', count: 1, collapsed: false },
      group,
      { type: 'member', key: 'l:b', row: { type: 'task', key: 'l:b', view: {} as DownloadTaskView }, depth: 1 },
      { type: 'task', key: 'l:y', view: {} as DownloadTaskView },
    ]
    expect(keysInVisualSpan(rows, 4, 0)).toEqual(['l:x', 'l:a', 'l:b', 'l:y'])
    expect(keysInVisualSpan(rows, 3, 3)).toEqual(['l:b'])
  })

  test('shift click ranges from the anchor to the last member over the visible sequence', () => {
    const result = selectGroupOnClick(state(['l:x'], 'l:x'), 'g', members, sequence, { shift: true, secondary: false })
    expect([...result.selected]).toEqual(['l:x', 'l:a', 'l:b'])
    expect(result.anchor).toBe('l:b')
    expect(result.focusedGroup).toBeNull()
  })
})
