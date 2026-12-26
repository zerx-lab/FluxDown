import type { BtFileDto, CustomCategoryDto } from '../../../lib/rpc/protocol'
import { BUILTIN_OTHER_ID, CategoryIndex } from '../model/categories'

export function btCategoryClassifier(rules: readonly CustomCategoryDto[]) {
  const other = rules.find((rule) => rule.builtinType === 'other')?.id ?? BUILTIN_OTHER_ID
  const index = new CategoryIndex(rules)
  return (path: string): string => {
    const name = path.slice(Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\')) + 1)
    return index.categoryOfFileName(name) ?? other
  }
}

export function btFileMatches(name: string, size: number, category: string, query: string, minSize: number, categories: ReadonlySet<string>): boolean {
  return (!minSize || size >= minSize) && (!categories.size || categories.has(category)) &&
    (!query || name.toLowerCase().includes(query))
}

// BT 文件选择窗的输入规则（与 GPUI `pages/selection.rs` 对齐）。
// 保存目录：预填是任务当前目录；只有修剪后非空且不同于预填才下发，引擎据此改目录后重开。
// 空输入在预填非空时禁止确认（不能把已有目录清成空）。
// 名称：预填是任务当前名称；同样只在修剪后非空且改过时下发，清空 = 沿用种子内名称。

/** 修剪后非空且不同于预填时返回修剪值，否则 `undefined`。 */
function changedInput(prefill: string, input: string): string | undefined {
  const trimmed = input.trim()
  if (trimmed === '' || trimmed === prefill.trim()) return undefined
  return trimmed
}

/** 下发值；`undefined` = 沿用当前目录（协议缺省）。 */
export function btSelectionSaveDir(prefill: string, input: string): string | undefined {
  return changedInput(prefill, input)
}

/** 下发的落盘名；`undefined` = 种子内名称（协议缺省）。清洗由引擎按文件名规则做。 */
export function btSelectionName(prefill: string, input: string): string | undefined {
  return changedInput(prefill, input)
}

/** 没勾选文件，或预填非空却把输入清空时，不能确认。 */
export function btSelectionCanConfirm(prefill: string, input: string, selectedCount: number): boolean {
  if (selectedCount <= 0) return false
  return prefill.trim() === '' || input.trim() !== ''
}

export type BtCategory = 'all' | 'video' | 'subtitle' | 'audio' | 'image' | 'other'
export type BtSortColumn = 'name' | 'size'
export type BtSortDirection = 'original' | 'ascending' | 'descending'
export interface BtSort { column: BtSortColumn; direction: BtSortDirection }
export interface BtFilter { query?: string; category?: BtCategory; extension?: string }

const CATEGORY_EXTENSIONS: Record<Exclude<BtCategory, 'all' | 'other'>, readonly string[]> = {
  video: ['mp4', 'mkv', 'avi', 'mov', 'wmv', 'webm', 'm4v', 'ts', 'm2ts', 'mpeg', 'mpg', 'flv', 'rmvb', '3gp'],
  subtitle: ['srt', 'ass', 'ssa', 'sub', 'vtt', 'smi', 'idx', 'sup'],
  audio: ['mp3', 'flac', 'aac', 'm4a', 'wav', 'ogg', 'opus', 'ape', 'wma', 'aiff'],
  image: ['jpg', 'jpeg', 'png', 'gif', 'webp', 'bmp', 'svg', 'avif', 'heic', 'tif', 'tiff'],
}

function btBaseName(path: string): string {
  return path.slice(path.lastIndexOf('/') + 1)
}

export function btExtension(path: string): string {
  const name = btBaseName(path)
  const dot = name.lastIndexOf('.')
  return dot <= 0 ? '' : name.slice(dot + 1).toLowerCase()
}

export function btCategory(path: string): Exclude<BtCategory, 'all'> {
  const extension = btExtension(path)
  for (const category of ['video', 'subtitle', 'audio', 'image'] as const) {
    if (CATEGORY_EXTENSIONS[category].includes(extension)) return category
  }
  return 'other'
}

export interface BtDirectory {
  name: string
  path: string
  dirs: Map<string, BtDirectory>
  files: BtFileDto[]
  indices: number[]
  size: number
}

export type BtTreeRow =
  | { type: 'dir'; key: string; name: string; depth: number; path: string; indices: readonly number[]; size: number; collapsed: boolean }
  | { type: 'file'; key: string; depth: number; file: BtFileDto; name: string }

/** The tree keeps torrent indices intact, including sparse/non-contiguous indices. */
export function buildBtTree(files: readonly BtFileDto[]): BtDirectory {
  const root: BtDirectory = { name: '', path: '', dirs: new Map(), files: [], indices: [], size: 0 }
  for (const file of files) {
    const parts = file.path.split('/').filter((part) => part !== '')
    let node = root
    node.indices.push(file.index)
    node.size += Math.max(0, file.size)
    for (const part of parts.slice(0, -1)) {
      let next = node.dirs.get(part)
      if (!next) {
        next = { name: part, path: node.path === '' ? part : `${node.path}/${part}`, dirs: new Map(), files: [], indices: [], size: 0 }
        node.dirs.set(part, next)
      }
      node = next
      node.indices.push(file.index)
      node.size += Math.max(0, file.size)
    }
    node.files.push(file)
  }
  return root
}

// Rust compares lowercase strings by Unicode scalar value, not the browser locale.
const compareName = (left: string, right: string): number => {
  const a = left.toLowerCase(), b = right.toLowerCase()
  let i = 0, j = 0
  while (i < a.length && j < b.length) {
    const x = a.codePointAt(i)!, y = b.codePointAt(j)!
    if (x !== y) return x - y
    i += x > 0xffff ? 2 : 1
    j += y > 0xffff ? 2 : 1
  }
  return (a.length - i) - (b.length - j)
}

export function nextBtSort(sort: BtSort, column: BtSortColumn): BtSort {
  return { column, direction: sort.column !== column || sort.direction === 'original' ? 'ascending' : sort.direction === 'ascending' ? 'descending' : 'original' }
}

/** Match scope ignores collapse but excludes nonmatching descendants from directory checkboxes. */
export function btTreeView(
  tree: BtDirectory,
  filter: BtFilter,
  sort: BtSort,
  collapsed: ReadonlySet<string>,
  matchesExtra?: (file: BtFileDto) => boolean,
) {
  const query = (filter.query ?? '').trim().toLowerCase()
  const extension = (filter.extension ?? '').toLowerCase()
  const category = filter.category === 'all' ? undefined : filter.category
  const matched = query || extension || category || matchesExtra ? new Set<number>() : null
  const matchingSizes = matched && new Map<BtDirectory, number>()
  if (matched && matchingSizes) {
    // Compute the filtered size before sorting siblings. Missing and zero-byte directories are distinct.
    const collectMatches = (node: BtDirectory): number | undefined => {
      let size: number | undefined
      for (const child of node.dirs.values()) {
        const childSize = collectMatches(child)
        if (childSize !== undefined) size = (size ?? 0) + childSize
      }
      for (const file of node.files) {
        if (query !== '' && !file.path.toLowerCase().includes(query)) continue
        if (category && btCategory(file.path) !== category) continue
        if (extension !== '' && btExtension(file.path) !== extension) continue
        if (matchesExtra && !matchesExtra(file)) continue
        matched.add(file.index)
        size = (size ?? 0) + Math.max(0, file.size)
      }
      if (size !== undefined) matchingSizes.set(node, size)
      return size
    }
    collectMatches(tree)
  }

  const rows: BtTreeRow[] = []
  const direction = sort.direction === 'original' ? 0 : sort.direction === 'ascending' ? 1 : -1
  const directorySize = (node: BtDirectory) => matchingSizes ? matchingSizes.get(node) : node.size
  const visit = (node: BtDirectory, depth: number) => {
    const directories = direction ? [...node.dirs.values()].sort((a, b) => direction * (
      sort.column === 'name' ? compareName(a.name, b.name) : (directorySize(a) ?? 0) - (directorySize(b) ?? 0)
    )) : node.dirs.values()
    for (const child of directories) {
      const size = directorySize(child)
      if (size === undefined) continue
      const isCollapsed = matched === null && collapsed.has(child.path)
      rows.push({
        type: 'dir', key: `d:${child.path}`, name: child.name, depth, path: child.path,
        indices: matched ? child.indices.filter((index) => matched.has(index)) : child.indices,
        size, collapsed: isCollapsed,
      })
      if (!isCollapsed) visit(child, depth + 1)
    }
    const files = direction ? [...node.files].sort((a, b) => direction * (
      sort.column === 'name' ? compareName(btBaseName(a.path), btBaseName(b.path)) : Math.max(0, a.size) - Math.max(0, b.size)
    )) : node.files
    for (const file of files) {
      if (matched && !matched.has(file.index)) continue
      rows.push({ type: 'file', key: `f:${file.index}`, depth, file, name: btBaseName(file.path) })
    }
  }
  visit(tree, 0)
  return { rows, matching: matched ? tree.indices.filter((index) => matched.has(index)) : tree.indices, visible: rows.flatMap((row) => row.type === 'file' ? [row.file.index] : []) }
}

export function btSelectionStats(files: readonly BtFileDto[], selected: ReadonlySet<number>) {
  let count = 0, size = 0
  for (const file of files) {
    if (!selected.has(file.index)) continue
    count += 1
    size += Math.max(0, file.size)
  }
  return { count, size }
}

export function btCheckState(indices: readonly number[], selected: ReadonlySet<number>): boolean | 'indeterminate' {
  const count = indices.reduce((sum, index) => sum + Number(selected.has(index)), 0)
  return count === 0 ? false : count === indices.length ? true : 'indeterminate'
}

export function btSetMany(selected: ReadonlySet<number>, indices: readonly number[], checked: boolean): ReadonlySet<number> {
  const next = new Set(selected)
  for (const index of indices) {
    if (checked) next.add(index)
    else next.delete(index)
  }
  return next
}

/** A filtered or collapsed-away anchor cannot pull invisible files into a Shift range. */
export function btRangeSelection(selected: ReadonlySet<number>, visible: readonly number[], anchor: number | null, target: number, checked: boolean): ReadonlySet<number> {
  const start = anchor === null ? -1 : visible.indexOf(anchor)
  const end = visible.indexOf(target)
  return btSetMany(selected, start < 0 || end < 0 ? [target] : visible.slice(Math.min(start, end), Math.max(start, end) + 1), checked)
}
