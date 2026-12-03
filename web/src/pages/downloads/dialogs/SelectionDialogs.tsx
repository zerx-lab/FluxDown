// 引擎发起的交互选择（HLS 画质 / BT 文件 / 插件变体）。
// 数据来自 `DaemonSnapshot.pendingSelections`（连接 hello 已声明 `client.selections`），
// 回答用 `daemon.selection.resolve`；服务端 `SelectionResolved` 事件把请求移出快照后对话框自然关闭。
// 与 GPUI `pages/selection.rs` 对齐：默认选择取 `defaultChoice`，超过 `deadlineUnixMs` 服务端按默认自动决定，
// HLS 没有取消入口。BT 可改名（只在改过时下发 `customName`）；BT 的「取消」按钮 = 连同已暂存数据删除任务
// （删除撤回选择请求，对话框随之关闭），关闭对话框（Esc / 关闭按钮）仍答复 `cancelled` 暂停任务。

import { ArrowDown, ArrowUp, ArrowUpDown, ChevronDown, ChevronRight } from 'lucide-react'
import { useMemo, useRef, useState } from 'react'
import { useT } from '../../../i18n'
import { hasSelectionDeadline, rpc, useAgent, usePref, useTasks } from '../../../lib/rpc'
import type { BtFileDto, HlsQualityOptionDto, ResolveVariantOptionDto, SelectionKind, SelectionOutcome, SelectionRequestDto } from '../../../lib/rpc'
import { SAVE_DIR_HISTORY_ENABLED_PREF, SAVE_DIR_HISTORY_PREF, readSaveDirHistory, saveDirChoices } from '../../../lib/saveDirHistory'
import { Button, Checkbox, Dialog, DialogFooter, FieldHint, FormField, Icon, Input, Select } from '../../../ui'
import { toastRpcError } from '../../../lib/rpcToast'
import { cn } from '../../../lib/cn'
import { byteUnit, useFileSizeUnits } from '../../../lib/fileSizeUnits'
import { formatBytes, useNow } from './utils'
import { PluginChoiceDialog } from './PluginChoiceDialog'
import { SaveDirCombo } from './SaveDirCombo'
import { btCategoryClassifier, btCheckState, btExtension, btFileMatches, btRangeSelection, btSelectionCanConfirm, btSelectionName, btSelectionSaveDir, btSelectionStats, btSetMany, btTreeView, buildBtTree, nextBtSort } from './btSelection'
import type { BtCategory, BtSort, BtSortColumn } from './btSelection'
import { BUILTIN_OTHER_ID, categoriesFromPreference } from '../model/categories'
import { categoryLabel } from '../state'
import { FileIcon } from '../../../lib/icon-pack'
import { PathText } from '../../../ui/PathText'


type ChoiceKind = Exclude<SelectionKind, { type: 'fileExists' | 'plugin' }>

/** 一次只展示队首请求；其余排队，前一个解决后自动轮到下一个。`fileExists` 由 `FileConflictDialog` 聚合处理，这里跳过。 */
export function SelectionHost({ requests }: { requests: readonly SelectionRequestDto[] }) {
  for (const request of requests) {
    const kind = request.kind
    if (kind.type === 'fileExists') continue
    if (kind.type === 'plugin') {
      return <PluginChoiceDialog key={request.requestId} request={request} site={kind.site} url={kind.url} candidates={kind.candidates} />
    }
    return <SelectionDialog key={request.requestId} request={request} kind={kind} />
  }
  return null
}

function defaultIndex(request: SelectionRequestDto, kind: 'hls' | 'variant', first: number): number {
  const choice = request.defaultChoice
  return choice.kind === kind ? choice.index : first
}

function SelectionDialog({ request, kind }: { request: SelectionRequestDto; kind: ChoiceKind }) {
  const units = useFileSizeUnits()
  const t = useT()
  const tasks = useTasks()
  const hasDeadline = hasSelectionDeadline(request)
  // 无截止（用户关闭了自动选择默认项）时不显示倒计时，也不必每秒重绘文件列表。
  const now = useNow(hasDeadline ? 1000 : null)
  const [submitting, setSubmitting] = useState(false)
  const [hlsIndex, setHlsIndex] = useState(() => defaultIndex(request, 'hls', kind.type === 'hls' ? (kind.options[0]?.index ?? 0) : 0))
  const [variantIndex, setVariantIndex] = useState(() => defaultIndex(request, 'variant', kind.type === 'variant' ? (kind.options[0]?.index ?? 0) : 0))
  const [btSelected, setBtSelected] = useState<ReadonlySet<number>>(() => {
    const choice = request.defaultChoice
    if (choice.kind === 'bt' && choice.indices.length > 0) return new Set(choice.indices)
    return new Set(kind.type === 'bt' ? kind.files.map((file) => file.index) : [])
  })
  const btPrefill = kind.type === 'bt' ? (kind.saveDir ?? '') : ''
  const [btSaveDir, setBtSaveDir] = useState(btPrefill)
  const historyEnabled = useAgent((snapshot) => snapshot.preferences.values[SAVE_DIR_HISTORY_ENABLED_PREF] !== false, true)
  const historyValue = useAgent((snapshot) => snapshot.preferences.values[SAVE_DIR_HISTORY_PREF], undefined)
  const saveDirHistory = useMemo(() => (historyEnabled ? readSaveDirHistory(historyValue) : []), [historyEnabled, historyValue])

  const task = tasks.find((item) => item.taskId === request.taskId)
  const taskName = task?.fileName || task?.originUrl || task?.url || ''
  // 名称预填任务当前名称（与 GPUI 一致）；下发只比对该预填。
  const btNamePrefill = task?.fileName ?? ''
  const [btName, setBtName] = useState(btNamePrefill)
  const remaining = hasDeadline ? Math.max(0, Math.floor((request.deadlineUnixMs - now) / 1000)) : null
  const cancellable = kind.type !== 'hls'

  const submit = async (call: () => Promise<unknown>) => {
    if (submitting) return
    setSubmitting(true)
    try {
      await call()
    } catch (error) {
      toastRpcError(error)
      setSubmitting(false)
    }
  }

  const resolve = (next: SelectionOutcome) => submit(() => rpc.daemon.selection.resolve({ requestId: request.requestId, outcome: next }))

  // BT 的取消即放弃这个任务：连同已暂存的数据一起删除，不留暂停项。
  const cancel = () => (kind.type === 'bt' ? submit(() => rpc.daemon.task.delete({ taskId: request.taskId, deleteFiles: true })) : resolve({ kind: 'cancelled' }))

  const confirm = () => {
    if (kind.type === 'hls') void resolve({ kind: 'hls', index: hlsIndex })
    else if (kind.type === 'variant') void resolve({ kind: 'variant', index: variantIndex })
    else {
      const saveDir = btSelectionSaveDir(btPrefill, btSaveDir)
      const customName = btSelectionName(btNamePrefill, btName)
      void resolve({ kind: 'bt', indices: [...btSelected].sort((a, b) => a - b), ...(saveDir ? { saveDir } : {}), ...(customName ? { customName } : {}) })
    }
  }

  let title: string
  let description: string
  if (kind.type === 'hls') {
    title = t('hlsQualityTitle')
    description = t('hlsQualityDesc')
  } else if (kind.type === 'bt') {
    title = t('btFileSelectTitle')
    description = kind.files.length === 1 ? t('btFileSelectDescSingle') : t('btFileSelectDesc', { count: kind.files.length })
  } else {
    title = t('resolveVariantTitle')
    description = t('resolveVariantDesc')
  }

  // BT：`indices` 为空数组在协议里表示「全部文件」，所以没有勾选时必须禁用确认。
  const btStats = useMemo(() => kind.type === 'bt' ? btSelectionStats(kind.files, btSelected) : { count: 0, size: 0 }, [kind, btSelected])
  const confirmLabel = kind.type === 'bt' ? t('btFileSelectConfirm', { count: btStats.count, size: formatBytes(btStats.size, units) }) : t('confirm')
  const canConfirm = kind.type !== 'bt' || btSelectionCanConfirm(btPrefill, btSaveDir, btStats.count)

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && cancellable) void resolve({ kind: 'cancelled' })
      }}
      modalLocked={!cancellable}
      size={kind.type === 'bt' ? 'xl' : 'md'}
      title={title}
      description={taskName ? `${description} · ${taskName}` : description}
      footer={
        <div className="flex flex-wrap items-center justify-between gap-2">
          {remaining === null ? <span /> : <FieldHint className="tabular">{t('selectionAutoDefaultIn', { seconds: remaining })}</FieldHint>}
          <DialogFooter className="ml-auto">
            {cancellable ? (
              <Button variant="outline" disabled={submitting} onClick={() => void cancel()}>
                {t('cancel')}
              </Button>
            ) : null}
            <Button variant="primary" disabled={submitting || !canConfirm} onClick={confirm}>
              {confirmLabel}
            </Button>
          </DialogFooter>
        </div>
      }
    >
      {kind.type === 'hls' ? (
        <HlsOptions options={kind.options} value={hlsIndex} onChange={setHlsIndex} />
      ) : kind.type === 'variant' ? (
        <VariantOptions options={kind.options} value={variantIndex} onChange={setVariantIndex} />
      ) : (
        <div className="flex flex-col gap-3">
          <FormField label={t('btFileColumnName')} htmlFor="bt-selection-name">
            <Input id="bt-selection-name" value={btName} onChange={(event) => setBtName(event.target.value)} />
          </FormField>
          <FormField label={t('saveDir')} htmlFor="bt-selection-save-dir">
            <SaveDirCombo
              id="bt-selection-save-dir"
              value={btSaveDir}
              placeholder={t('selectSaveDir')}
              choices={saveDirChoices([], saveDirHistory, btSaveDir)}
              label={t('saveDirRecent')}
              onChange={setBtSaveDir}
            />
          </FormField>
          <BtFiles files={kind.files} selected={btSelected} stats={btStats} onSelectedChange={setBtSelected} />
        </div>
      )}
    </Dialog>
  )
}

// ── HLS / 变体：单选列表 ──

function OptionRowButton({ selected, onSelect, children }: { selected: boolean; onSelect: () => void; children: React.ReactNode }) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={selected}
      onClick={onSelect}
      className={cn(
        'flex min-h-control w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm coarse:min-h-touch',
        selected ? 'bg-accent' : 'hover:bg-row-hover',
      )}
    >
      <span
        className={cn('flex size-4 shrink-0 items-center justify-center rounded-full border', selected ? 'border-primary' : 'border-input')}
        aria-hidden
      >
        {selected ? <span className="size-2 rounded-full bg-primary" /> : null}
      </span>
      <span className="min-w-0 flex-1">{children}</span>
    </button>
  )
}

function HlsOptions({ options, value, onChange }: { options: readonly HlsQualityOptionDto[]; value: number; onChange: (index: number) => void }) {
  return (
    <div role="radiogroup" className="flex flex-col gap-0.5">
      {options.map((option) => (
        <OptionRowButton key={option.index} selected={option.index === value} onSelect={() => onChange(option.index)}>
          <span className="tabular">
            {option.width}×{option.height} · {Math.round(option.bandwidth / 1000)} kbps
          </span>
        </OptionRowButton>
      ))}
    </div>
  )
}

function VariantOptions({
  options,
  value,
  onChange,
}: {
  options: readonly ResolveVariantOptionDto[]
  value: number
  onChange: (index: number) => void
}) {
  const units = useFileSizeUnits()
  return (
    <div role="radiogroup" className="flex flex-col gap-0.5">
      {options.map((option) => (
        <OptionRowButton key={option.index} selected={option.index === value} onSelect={() => onChange(option.index)}>
          <div className="truncate text-sm">{option.label}</div>
          <div className="tabular truncate text-xs text-muted-foreground">
            {[option.container, option.width > 0 && option.height > 0 ? `${option.width}×${option.height}` : '', option.totalBytes > 0 ? formatBytes(option.totalBytes, units) : '']
              .filter((part) => part !== '')
              .join(' · ')}
          </div>
        </OptionRowButton>
      ))}
    </div>
  )
}

// ── BT：文件树 ──

function BtFiles({
  files,
  selected,
  stats,
  onSelectedChange,
}: {
  files: readonly BtFileDto[]
  selected: ReadonlySet<number>
  stats: { count: number; size: number }
  onSelectedChange: (selected: ReadonlySet<number>) => void
}) {
  const units = useFileSizeUnits()
  const t = useT()
  const [filter, setFilter] = useState('')
  const [expanded, setExpanded] = useState(false)
  const [minSize, setMinSize] = useState(0)
  const [categories, setCategories] = useState<ReadonlySet<string>>(new Set())
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(new Set())
  const [category, setCategory] = useState<BtCategory>('all')
  const [extension, setExtension] = useState('')
  const [sort, setSort] = useState<BtSort>({ column: 'name', direction: 'original' })
  const anchor = useRef<number | null>(null)
  const shift = useRef(false)

  const categoriesPref = usePref('custom_categories')
  const rules = useMemo(() => categoriesFromPreference(categoriesPref), [categoriesPref])
  const tree = useMemo(() => buildBtTree(files), [files])
  const extensions = useMemo(() => [...new Set(files.map((file) => btExtension(file.path)))].filter(Boolean).sort(), [files])
  const { categoryByIndex, counts } = useMemo(() => {
    const categoryByIndex = new Map<number, string>()
    const counts = new Map<string, number>()
    if (files.length <= 1) return { categoryByIndex, counts }
    const classify = btCategoryClassifier(rules)
    for (const file of files) {
      const category = classify(file.path)
      categoryByIndex.set(file.index, category)
      counts.set(category, (counts.get(category) ?? 0) + 1)
    }
    return { categoryByIndex, counts }
  }, [files, rules])
  const query = expanded ? filter.trim() : ''
  const customFiltering = expanded && (minSize > 0 || categories.size > 0)
  const filterCategory = expanded ? category : 'all'
  const filterExtension = expanded ? extension : ''
  const filtering = query !== '' || customFiltering || filterCategory !== 'all' || filterExtension !== ''
  const { rows, matching, visible } = useMemo(() => btTreeView(tree, {
    query, category: filterCategory, extension: filterExtension,
  }, sort, collapsed, customFiltering
    ? (file) => btFileMatches(file.path, file.size, categoryByIndex.get(file.index) ?? BUILTIN_OTHER_ID, '', minSize, categories)
    : undefined), [tree, query, filterCategory, filterExtension, sort, collapsed, customFiltering, minSize, categories, categoryByIndex])

  const setMany = (indices: readonly number[], checked: boolean) => onSelectedChange(btSetMany(selected, indices, checked))
  const toggleFile = (index: number, checked: boolean) => {
    onSelectedChange(shift.current ? btRangeSelection(selected, visible, anchor.current, index, checked) : btSetMany(selected, [index], checked))
    anchor.current = index
  }
  const sortLabel = (column: BtSortColumn) => {
    const direction = sort.column === column ? sort.direction : 'original'
    return t(direction === 'original' ? 'btFileSortOriginal' : direction === 'ascending' ? 'btFileSortAscending' : 'btFileSortDescending')
  }
  const seenCategoryIds = new Set<string>()
  const categoryLabels = rules.flatMap((rule) => {
    if (seenCategoryIds.has(rule.id)) return []
    seenCategoryIds.add(rule.id)
    return [[rule.id, categoryLabel(t, rule)] as const]
  })
  if (!seenCategoryIds.has(BUILTIN_OTHER_ID) && !rules.some((rule) => rule.builtinType === 'other')) {
    categoryLabels.push([BUILTIN_OTHER_ID, t('categoryOther')])
  }

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <Button variant="outline" disabled={filtering && !visible.length} onClick={() => filtering ? setMany(visible, true) : onSelectedChange(new Set(tree.indices))}>
          {t(filtering ? 'btFilterSelectVisible' : 'btFileSelectAll')}
        </Button>
        <Button variant="outline" disabled={filtering && !visible.length} onClick={() => filtering ? setMany(visible, false) : onSelectedChange(new Set())}>
          {t(filtering ? 'btFilterClearVisible' : 'deselectAll')}
        </Button>
        {files.length > 1 && (
          <Button variant="outline" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
            {t(expanded ? 'btFilterHide' : 'btFilterShow')}
          </Button>
        )}
        <span className="tabular ml-auto text-xs text-muted-foreground">
          {t('selectedCount', { n: stats.count })} · {formatBytes(stats.size, units)}
        </span>
      </div>
      {expanded && (
        <div className="flex flex-col gap-2">
          <Input aria-label={t('webSelectionFilterPlaceholder')} value={filter} onChange={(event) => setFilter(event.target.value)} placeholder={t('webSelectionFilterPlaceholder')} spellCheck={false} />
          <div className="flex flex-wrap gap-2">
            {categoryLabels.map(([category, label]) => {
              const count = counts.get(category)
              if (!count) return null
              const pressed = categories.has(category)
              return <Button key={category} variant={pressed ? 'primary' : 'outline'} aria-pressed={pressed} onClick={() => {
                const next = new Set(categories)
                if (!next.delete(category)) next.add(category)
                setCategories(next)
              }}>{label} {count}</Button>
            })}
          </div>
          <label className="flex flex-wrap items-center gap-2 text-sm">
            {t('btFilterMinSize')}
            <select className="rounded-md border border-hairline bg-background p-1" value={minSize} onChange={(event) => setMinSize(Number(event.target.value))}>
              <option value={0}>{t('btFilterAnySize')}</option>
              <option value={10 * 1024 * 1024}>10 {byteUnit(2, units)}</option>
              <option value={100 * 1024 * 1024}>100 {byteUnit(2, units)}</option>
              <option value={1024 * 1024 * 1024}>1 {byteUnit(3, units)}</option>
            </select>
          </label>
          <div className="grid grid-cols-2 gap-2">
            <Select<BtCategory>
              value={category}
              onValueChange={setCategory}
              aria-label={t('mobileFileType')}
              options={(['all', 'video', 'subtitle', 'audio', 'image', 'other'] as const).map((value) => ({
                value, label: t({ all: 'btFileFilterAll', video: 'btFileFilterVideo', subtitle: 'btFileFilterSubtitle', audio: 'btFileFilterAudio', image: 'btFileFilterImage', other: 'btFileFilterOther' }[value]),
              }))}
            />
            <Select
              value={extension === '' ? 'all' : `.${extension}`}
              onValueChange={(value) => setExtension(value === 'all' ? '' : value.slice(1))}
              aria-label={t('extensionsLabel')}
              options={[{ value: 'all', label: t('btFileExtensionAll') }, ...extensions.map((value) => ({ value: `.${value}`, label: `.${value}` }))]}
            />
          </div>
        </div>
      )}
      <div className="flex items-center gap-2">
        {(['name', 'size'] as const).map((column) => (
          <Button key={column} variant="ghost" title={sortLabel(column)} aria-label={`${t(column === 'name' ? 'btFileColumnName' : 'btFileColumnSize')} · ${sortLabel(column)}`} onClick={() => setSort(nextBtSort(sort, column))}>
            {t(column === 'name' ? 'btFileColumnName' : 'btFileColumnSize')}
            <Icon icon={sort.column !== column || sort.direction === 'original' ? ArrowUpDown : sort.direction === 'ascending' ? ArrowUp : ArrowDown} size="sm" />
          </Button>
        ))}
      </div>
      <div className="max-h-[52dvh] overflow-y-auto rounded-md border border-hairline p-1 mobile:max-h-none">
        {rows.length === 0 && filtering && <FieldHint>{t('btFilterNoMatches')}</FieldHint>}
        {rows.map((row) => {
          const indent = { paddingLeft: `${4 + Math.min(row.depth, 6) * 16}px` }
          if (row.type === 'dir') {
            return (
              <div key={row.key} className="flex min-h-control items-center gap-1 rounded-sm pr-2 hover:bg-row-hover coarse:min-h-touch" style={indent}>
                <button
                  type="button"
                  className="flex size-6 shrink-0 items-center justify-center rounded-sm text-muted-foreground hover:text-foreground coarse:size-touch"
                  aria-label={row.name}
                  aria-expanded={!row.collapsed}
                  disabled={filtering}
                  onClick={() =>
                    setCollapsed((prev) => {
                      const next = new Set(prev)
                      if (!next.delete(row.path)) next.add(row.path)
                      return next
                    })
                  }
                >
                  <Icon icon={row.collapsed ? ChevronRight : ChevronDown} size="md" />
                </button>
                <label className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 text-sm">
                  <Checkbox checked={btCheckState(row.indices, selected)} onCheckedChange={(checked) => setMany(row.indices, checked)} />
                  <FileIcon name={row.name} kind="directory" size="var(--fx-icon-md)" className="text-muted-foreground" />
                  <PathText path={row.name} title={row.path} className="flex-1 font-medium" />
                  <span className="tabular shrink-0 text-xs text-muted-foreground">{formatBytes(row.size, units)}</span>
                </label>
              </div>
            )
          }
          const checked = selected.has(row.file.index)
          return (
            <label
              key={row.key}
              className={cn('flex min-h-control cursor-pointer items-center gap-2 rounded-sm pr-2 text-sm coarse:min-h-touch', checked ? 'bg-accent' : 'hover:bg-row-hover')}
              style={{ ...indent, paddingLeft: `${4 + 24 + Math.min(row.depth, 6) * 16}px`, contentVisibility: 'auto', containIntrinsicSize: 'auto 32px' }}
              onClickCapture={(event) => { shift.current = event.shiftKey }}
              onKeyDownCapture={(event) => { shift.current = event.shiftKey }}
            >
              <Checkbox checked={checked} onCheckedChange={(next) => toggleFile(row.file.index, next)} aria-label={row.file.path} />
              <PathText path={row.name} title={row.file.path} className="flex-1" />
              <span className="tabular shrink-0 text-xs text-muted-foreground">{formatBytes(Math.max(0, row.file.size), units)}</span>
            </label>
          )
        })}
      </div>
      {filtering && matching.length > visible.length ? (
        <div className="flex flex-wrap gap-2">
          <Button variant="ghost" onClick={() => setMany(matching, true)}>
            {t('btFileSelectMatches')}
          </Button>
          <Button variant="ghost" onClick={() => setMany(matching, false)}>
            {t('btFileDeselectMatches')}
          </Button>
        </div>
      ) : null}
    </div>
  )
}
