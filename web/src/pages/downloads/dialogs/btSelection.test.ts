import { describe, expect, test } from 'bun:test'
import { builtinDefaults, categoriesFromPreference } from '../model/categories'
import { btCategoryClassifier, btCheckState, btExtension, btFileMatches, btRangeSelection, btSelectionCanConfirm, btSelectionName, btSelectionSaveDir, btSelectionStats, btSetMany, btTreeView, buildBtTree, nextBtSort } from './btSelection'
import type { BtFilter, BtSort, BtTreeRow } from './btSelection'
import type { BtFileDto } from '../../../lib/rpc'

describe('btSelectionSaveDir', () => {
  test('未改、空白、与预填相同都不下发', () => {
    expect(btSelectionSaveDir('/data', '/data')).toBeUndefined()
    expect(btSelectionSaveDir('/data', '  /data  ')).toBeUndefined()
    expect(btSelectionSaveDir('/data', '   ')).toBeUndefined()
    expect(btSelectionSaveDir('', '  ')).toBeUndefined()
    expect(btSelectionSaveDir(' /data ', '/data')).toBeUndefined()
  })

  test('修剪后非空且不同于预填才下发', () => {
    expect(btSelectionSaveDir('/data', ' /new ')).toBe('/new')
    expect(btSelectionSaveDir('', '/new')).toBe('/new')
  })
})

describe('btSelectionName', () => {
  test('未改、空白都不下发（沿用种子内名称）', () => {
    expect(btSelectionName('Pack', 'Pack')).toBeUndefined()
    expect(btSelectionName('Pack', '  Pack ')).toBeUndefined()
    expect(btSelectionName('Pack', '   ')).toBeUndefined()
  })

  test('改过才下发修剪后的名字', () => {
    expect(btSelectionName('Pack', ' 我的剧集 ')).toBe('我的剧集')
    expect(btSelectionName('', 'Pack')).toBe('Pack')
  })
})

describe('btSelectionCanConfirm', () => {
  test('预填非空且输入被清空时禁用；空预填允许空输入', () => {
    expect(btSelectionCanConfirm('/data', '  ', 1)).toBe(false)
    expect(btSelectionCanConfirm('', '', 1)).toBe(true)
    expect(btSelectionCanConfirm('/data', '/other', 1)).toBe(true)
  })

  test('没有勾选文件时禁用', () => {
    expect(btSelectionCanConfirm('/data', '/data', 0)).toBe(false)
  })
})

test('BT filters intersect full path, minimum size (binary MB) and any selected category', () => {
  const min = 10 * 1024 * 1024
  const files = [
    { index: 8, path: 'Season/Trailer.MKV', size: min },
    { index: 23, path: 'Extras/Trailer.MP3', size: min + 1 },
    { index: 35, path: 'Extras/Trailer.mp4', size: min - 1 },
    { index: 37, path: 'Trailer/episode.mkv', size: 15_000_000 },
    { index: 42, path: 'Season/Trailer.srt', size: min },
    { index: 50, path: 'Season/other.mkv', size: min },
  ]
  const categories = new Set(['builtin_video', 'builtin_audio'])
  const classify = btCategoryClassifier(builtinDefaults())
  const matches = ({ path, size }: BtFileDto) => btFileMatches(path, size, classify(path), '', min, categories)
  const tree = buildBtTree(files)
  const sort = { column: 'name', direction: 'original' } as const
  expect(btTreeView(tree, { query: 'trailer' }, sort, new Set(), matches).matching).toEqual([8, 23, 37])
  expect(btTreeView(tree, { query: 'trailer', extension: 'mkv' }, sort, new Set(), matches).matching).toEqual([8, 37])
  expect(btFileMatches('Season/Trailer.srt', min, 'other', 'srt', 0, new Set())).toBe(true)
})

test('dots in directories and leading dots do not determine the file category', () => {
  const classify = btCategoryClassifier(builtinDefaults())
  expect(classify('Season.mkv/README')).toBe('builtin_other')
  expect(classify('Extras/.mkv')).toBe('builtin_other')
})

test('BT category filtering honors saved custom categories and edited built-in extensions', () => {
  const video = { ...builtinDefaults()[1]!, extensions: ['avi'], position: 3 }
  const subtitles = { ...video, id: 'subtitles', builtinType: null, name: 'Subtitles', position: 2, extensions: ['.SRT', 'avi'] }
  const regex = { ...subtitles, id: 'regex', position: 1, matchMode: 'regex' }
  const classify = btCategoryClassifier(categoriesFromPreference([video, subtitles, regex]))
  const paths = ['Season/Track.srt', 'Season/Track.AVI', 'Season/Track.mkv']
  const selected = new Set(['subtitles'])

  expect(paths.filter((path) => btFileMatches(path, 1, classify(path), '', 0, selected))).toEqual(paths.slice(0, 2))
  expect(classify(paths[2]!)).toBe('builtin_other')
})

test('BT uses an anchored filename regex before the video extension and ignores URL rules', () => {
  const video = { ...builtinDefaults()[1]!, position: 4 }
  const episodes = { ...video, id: 'episodes', builtinType: null, position: 2, matchMode: 'regex', regexPattern: '^S\\d+E\\d+' }
  const site = { ...episodes, id: 'site', position: 1, matchMode: 'url', urlPattern: '*' }
  const duplicate = { ...episodes, position: 3, regexPattern: '^trailer' }
  const classify = btCategoryClassifier(categoriesFromPreference([duplicate, video, episodes, site]))
  const paths = ['Season\\s01e02.MKV', 'Season/trailer.MKV', 'S01E02/notes.txt']
  expect(paths.map(classify)).toEqual(['episodes', video.id, 'builtin_other'])
  expect(paths.filter((path) => btFileMatches(path, 1, classify(path), '', 0, new Set(['episodes'])))).toEqual(paths.slice(0, 1))
})

interface SelectionCase extends BtFilter {
  name: string
  sort?: BtSort
  collapsed?: string[]
  selected: number[]
  expectedMatching: number[]
  expectedVisible: number[]
  expectedCount: number
  expectedSize: number
}
declare const Bun: { file(path: URL): { json(): Promise<unknown> } }
const fixture = await Bun.file(new URL('../../../../../crates/downloads/tests/fixtures/bt_selection_cases.json', import.meta.url)).json() as {
  files: BtFileDto[]
  cases: SelectionCase[]
}

describe('BT selection shared consumer cases', () => {
  for (const item of fixture.cases) {
    test(item.name, () => {
      const view = btTreeView(buildBtTree(fixture.files), item, item.sort ?? { column: 'name', direction: 'original' }, new Set(item.collapsed))
      expect(view.matching).toEqual(item.expectedMatching)
      expect(view.visible).toEqual(item.expectedVisible)
      expect(btSelectionStats(fixture.files, new Set(item.selected))).toEqual({ count: item.expectedCount, size: item.expectedSize })
    })
  }

  test('directory tri-state, size and toggles respect matching descendants until filters are cleared', () => {
    const tree = buildBtTree(fixture.files)
    const sort = { column: 'name', direction: 'ascending' } as const
    const collapsed = new Set(['Pack/Subs'])
    const filtered = btTreeView(tree, { category: 'subtitle', query: 'zh' }, sort, collapsed)
    const filteredPack = filtered.rows.find((row) => row.type === 'dir' && row.path === 'Pack')
    if (filteredPack?.type !== 'dir') throw new Error('Matching ancestor must remain visible')
    const selected = new Set([17])
    expect(btCheckState(filteredPack.indices, selected)).toBe(false)
    expect(filteredPack.size).toBe(fixture.files.find((file) => file.index === 42)?.size)
    const filteredSelection = btSetMany(selected, filteredPack.indices, true)
    expect([...filteredSelection]).toEqual([17, 42])
    expect(btCheckState(filteredPack.indices, filteredSelection)).toBe(true)

    const complete = btTreeView(tree, {}, sort, collapsed)
    const pack = complete.rows.find((row) => row.type === 'dir' && row.path === 'Pack')
    if (pack?.type !== 'dir') throw new Error('Unfiltered ancestor must remain visible')
    expect(btCheckState(pack.indices, filteredSelection)).toBe('indeterminate')
    const all = btSetMany(filteredSelection, pack.indices, true)
    expect([...all].sort((a, b) => a - b)).toEqual([2, 9, 17, 42, 63])
    expect(btCheckState(pack.indices, btSetMany(all, pack.indices, false))).toBe(false)
  })

  test('size sorting uses displayed matching totals and restores full sizes and collapse when cleared', () => {
    const tree = buildBtTree([
      { index: 41, path: 'Larger/Inner/part.srt', size: 30 },
      { index: 99, path: 'Smaller/hidden.mkv', size: 1000 },
      { index: 7, path: 'Smaller/part.srt', size: 8 },
      { index: 42, path: 'Larger/part.srt', size: 20 },
      { index: 12, path: 'Excluded/hidden.mkv', size: 999 },
      { index: 84, path: 'Zero/part.srt', size: 0 },
    ])
    const collapsed = new Set(['Smaller'])
    const filtered = (direction: BtSort['direction']) =>
      btTreeView(tree, { extension: 'srt' }, { column: 'size', direction }, collapsed)
    const directories = (rows: readonly BtTreeRow[]) => rows.flatMap((row) =>
      row.type === 'dir' && row.depth === 0 ? [[row.path, row.size, row.indices, row.collapsed]] : [])

    const ascending = filtered('ascending')
    expect(directories(ascending.rows)).toEqual([
      ['Zero', 0, [84], false], ['Smaller', 8, [7], false], ['Larger', 50, [41, 42], false],
    ])
    expect(ascending.visible).toEqual([84, 7, 41, 42])
    expect(directories(filtered('descending').rows)).toEqual([
      ['Larger', 50, [41, 42], false], ['Smaller', 8, [7], false], ['Zero', 0, [84], false],
    ])

    const complete = btTreeView(tree, {}, { column: 'size', direction: 'ascending' }, collapsed)
    expect(directories(complete.rows)).toEqual([
      ['Zero', 0, [84], false], ['Larger', 50, [41, 42], false], ['Excluded', 999, [12], false],
      ['Smaller', 1008, [99, 7], true],
    ])
    expect(complete.visible).toEqual([84, 41, 42, 12])
  })

  test('Shift uses the current visible order for both selecting and clearing without affecting collapsed files', () => {
    const view = btTreeView(buildBtTree(fixture.files), {}, { column: 'name', direction: 'ascending' }, new Set(['Pack/Subs']))
    expect(view.visible).toEqual([5, 2, 63, 17, 88])
    const selected = btRangeSelection(new Set([42]), view.visible, 2, 17, true)
    expect([...selected]).toEqual([42, 2, 63, 17])
    expect([...btRangeSelection(selected, view.visible, 17, 2, false)]).toEqual([42])
    expect([...btRangeSelection(new Set(), view.visible, 42, 17, true)]).toEqual([17])
  })

  test('sort cycles back to the untouched torrent order; equal keys are stable', () => {
    const files = [{ index: 44, path: 'same.MKV', size: 4 }, { index: 3, path: 'Same.mkv', size: 4 }, { index: 91, path: 'A.mkv', size: 1 }]
    const tree = buildBtTree(files)
    let sort: BtSort = { column: 'name', direction: 'original' }
    sort = nextBtSort(sort, 'name')
    expect(btTreeView(tree, {}, sort, new Set()).visible).toEqual([91, 44, 3])
    sort = nextBtSort(sort, 'name')
    expect(btTreeView(tree, {}, sort, new Set()).visible).toEqual([44, 3, 91])
    sort = nextBtSort(sort, 'name')
    expect(btTreeView(tree, {}, sort, new Set()).visible).toEqual([44, 3, 91])
    expect(files.map((file) => file.index)).toEqual([44, 3, 91])
  })

  test('zero-byte, non-BMP and repeated-space names remain selectable by their original indices', () => {
    const files = [{ index: 71, path: '深层/  字幕 🎞️.SRT', size: 0 }, { index: 8, path: '深层/README', size: 5_000_000_000 }]
    const selected = new Set([71, 8, 999])
    const view = btTreeView(buildBtTree(files), { query: '  字幕', extension: 'srt' }, { column: 'size', direction: 'descending' }, new Set())
    expect(view.matching).toEqual([71])
    expect(btSelectionStats(files, selected)).toEqual({ count: 2, size: 5_000_000_000 })
    expect(btExtension('folder.srt/README')).toBe('')
  })
})
