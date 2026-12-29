// 设置 › BT › 封禁名单（crates/settings/src/sections/bt_guard_bans.rs）：分层 / 规则筛选、搜索、剩余时长、
// 批量解除、手动添加、加白、导出。宽屏是表格，窄屏每条折行。

import { Shield } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { useT } from '../../../../../i18n'
import { cn } from '../../../../../lib/cn'
import {
  BT_GUARD_LAYERS_FILTER,
  BT_GUARD_RULE_FILTER,
  DEFAULT_ENTRY_FILTER,
  EVIDENCE_FACT_KEYS,
  canRemoveEntry,
  canWhitelistEntry,
  RemainingClock,
  chunkIds,
  countdownIntervalMs,
  entriesQuery,
  evidenceFacts,
  formatRemaining,
  removableIds,
} from '../../../../../lib/btGuard'
import type { EntryFilter } from '../../../../../lib/btGuard'
import { rpc } from '../../../../../lib/rpc'
import type { BtGuardEntryDto, BtGuardLayer, BtGuardRule } from '../../../../../lib/rpc'
import { toastRpcError } from '../../../../../lib/rpcToast'
import { Badge, Button, Checkbox, EmptyState, Input, Select, Tooltip, toast, useIsCoarsePointer, useIsMobile } from '../../../../../ui'
import { formatBytes } from '../../../../downloads/model/task'
import { SettingsCustomRow, SettingsSection, camel, optionalText } from '../../../kit'
import { formatUnix } from '../../subscription/listFormat'
import { actionTone } from './actionTone'
import { AddEntryDialog } from './AddEntryDialog'
import { EvidenceFacts } from './EvidenceFacts'
import { useGuardFeed, useNow } from './useGuard'

const SEARCH_DEBOUNCE_MS = 300

/** 宽屏列：勾选 / 地址 / 分层 / 动作 / 规则 / 原因 / 剩余 / 操作。 */
const COLUMNS = 'desktop:grid desktop:grid-cols-[22px_172px_84px_72px_116px_minmax(0,1fr)_96px_160px]'

function ruleLabel(t: (key: string) => string, rule: string): string {
  return optionalText(t, `btGuardRule${camel(rule)}`) ?? rule
}

function EntryRow({
  entry,
  remainingSecs,
  selected,
  disabled,
  onToggle,
  onRelease,
  onAllow,
}: {
  entry: BtGuardEntryDto
  remainingSecs: number | undefined
  selected: boolean
  disabled: boolean
  onToggle: () => void
  onRelease: () => void
  onAllow: () => void
}) {
  const t = useT()
  const mobile = useIsMobile()
  const coarse = useIsCoarsePointer()
  // 触屏与窄屏没有悬停提示，来源 / 证据直接写在行内。
  const inline = mobile || coarse
  const removable = canRemoveEntry(entry)
  const reason = entry.reason?.trim() ?? ''
  const source = entry.source?.trim() ?? ''
  const rule = entry.rule ? ruleLabel(t, entry.rule) : null
  const details = inline
    ? ''
    : [
        entry.cidr,
        reason,
        source,
        entry.createdAt > 0 ? formatUnix(entry.createdAt) : '',
        ...evidenceFacts(entry.evidence, formatBytes).map((fact) => `${t(EVIDENCE_FACT_KEYS[fact.id])}: ${fact.value}`),
        removable ? '' : t('btGuardCloudEntryHint'),
      ]
        .filter((line) => line !== '')
        .join('\n')
  const allow = (
    <Button variant="outline" disabled={disabled} onClick={onAllow}>
      {t('btGuardAllowEntry')}
    </Button>
  )
  return (
    <li className={cn('flex flex-wrap items-center gap-2 border-b border-hairline px-2 py-1.5 text-sm last:border-b-0 hover:bg-row-hover', COLUMNS)}>
      <Checkbox checked={selected} disabled={!removable} aria-label={entry.cidr} onCheckedChange={onToggle} />
      <Tooltip content={details === '' ? null : <span className="whitespace-pre-line break-words">{details}</span>}>
        <span tabIndex={0} className="min-w-0 font-mono text-xs text-foreground mobile:flex-1 mobile:break-all desktop:truncate">
          {entry.cidr}
        </span>
      </Tooltip>
      <span className="truncate text-muted-foreground">{t(`btGuardLayer${camel(entry.layer)}`)}</span>
      <span className="min-w-0">
        <Badge tone={actionTone(entry.action)}>{t(`btGuardAction${camel(entry.action)}`)}</Badge>
      </span>
      <span title={rule ?? undefined} className={cn('truncate text-muted-foreground', rule === null && 'mobile:hidden')}>
        {rule ?? '—'}
      </span>
      <span title={reason} className={cn('min-w-0 truncate whitespace-pre text-muted-foreground mobile:basis-full', reason === '' && 'mobile:hidden')}>
        {reason}
      </span>
      <span className="tabular truncate">{formatRemaining(t, remainingSecs)}</span>
      <div className="flex items-center justify-end gap-1 mobile:ml-auto">
        {canWhitelistEntry(entry) ? removable ? allow : <Tooltip content={t('btGuardCloudEntryHint')}>{allow}</Tooltip> : null}
        {removable ? (
          <Button variant="outline" disabled={disabled} onClick={onRelease}>
            {t('btGuardRelease')}
          </Button>
        ) : null}
      </div>
      {inline ? (
        <div className="flex min-w-0 basis-full flex-col gap-1 empty:hidden desktop:col-span-full">
          {source !== '' ? <span className="truncate text-xs text-muted-foreground">{source}</span> : null}
          <EvidenceFacts evidence={entry.evidence} />
          {removable ? null : <span className="text-xs text-muted-foreground">{t('btGuardCloudEntryHint')}</span>}
        </div>
      ) : null}
    </li>
  )
}

function download(text: string, name: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: 'text/plain;charset=utf-8' }))
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = name
  anchor.setAttribute('data-fluxdown-skip', '1')
  document.body.append(anchor)
  anchor.click()
  anchor.remove()
  setTimeout(() => URL.revokeObjectURL(url), 10_000)
}

/** `adding` 由页标题右侧的「添加条目」按钮控制。 */
export function GuardBansTab({ adding, onAddingChange }: { adding: boolean; onAddingChange: (open: boolean) => void }) {
  const t = useT()
  const [filter, setFilter] = useState<EntryFilter>(DEFAULT_ENTRY_FILTER)
  const [queryDraft, setQueryDraft] = useState('')
  const [selected, setSelected] = useState<ReadonlySet<number>>(new Set())
  const [busy, setBusy] = useState(false)
  const busyRef = useRef(false)

  useEffect(() => {
    const timer = window.setTimeout(() => setFilter((prev) => (prev.query === queryDraft ? prev : { ...prev, query: queryDraft })), SEARCH_DEBOUNCE_MS)
    return () => window.clearTimeout(timer)
  }, [queryDraft])

  const key = `${filter.layer}|${filter.rule}|${filter.query.trim()}`
  const feed = useGuardFeed<BtGuardEntryDto>((offset, limit) => rpc.daemon.bt.guard.entries.list({ ...entriesQuery(filter, 0, limit), offset }), key)
  const { items } = feed
  const clock = useRef(new RemainingClock())
  clock.current.observe(items, Date.now())
  const remaining = items.map((item) => clock.current.secs(item, Date.now()))
  useNow(countdownIntervalMs(remaining))

  useEffect(() => {
    setSelected((prev) => {
      const present = new Set(items.map((item) => item.id))
      const next = new Set([...prev].filter((id) => present.has(id)))
      return next.size === prev.size ? prev : next
    })
  }, [items])

  const filtered = filter.layer !== 'all' || filter.rule !== 'all' || filter.query.trim() !== ''
  const ids = removableIds(items, selected)
  const selectable = items.filter(canRemoveEntry)
  const allSelected = selectable.length > 0 && selectable.every((item) => selected.has(item.id))

  const toggle = (id: number) =>
    setSelected((prev) => {
      const next = new Set(prev)
      if (!next.delete(id)) next.add(id)
      return next
    })

  /** 同一时刻只允许一个变更操作（ref 守卫，避免两次点击落在同一次渲染内）。 */
  const run = async (work: () => Promise<void>) => {
    if (busyRef.current) return
    busyRef.current = true
    setBusy(true)
    try {
      await work()
    } finally {
      busyRef.current = false
      setBusy(false)
    }
  }

  const release = (targets: readonly number[]) =>
    run(async () => {
      if (targets.length === 0) return
      let removed = 0
      try {
        for (const chunk of chunkIds(targets)) removed += (await rpc.daemon.bt.guard.entries.remove({ ids: chunk })).removed
        toast.key('btGuardReleased', 'success', { n: removed })
      } catch (failure) {
        if (removed > 0) toast.key('btGuardReleased', 'success', { n: removed })
        toastRpcError(failure)
      } finally {
        setSelected(new Set())
        feed.reload()
      }
    })

  const allow = (entry: BtGuardEntryDto) =>
    run(async () => {
      try {
        await rpc.daemon.bt.guard.entries.add({ cidr: entry.cidr, action: 'allow', reason: '' })
        toast.key('btGuardAllowed', 'success', { cidr: entry.cidr })
        feed.reload()
      } catch (failure) {
        toastRpcError(failure)
      }
    })

  const exportList = () =>
    run(async () => {
      try {
        const result = await rpc.daemon.bt.guard.export(filter.layer === 'all' ? {} : { layer: filter.layer })
        download(result.text, `fluxdown-bt-guard-${filter.layer}.txt`)
        toast.key('btGuardExportDone', 'success', { n: result.lines })
      } catch (failure) {
        toastRpcError(failure)
      }
    })

  const layerOptions = BT_GUARD_LAYERS_FILTER.map((value) => ({ value, label: t(`btGuardLayer${camel(value)}`) }))
  const ruleOptions = BT_GUARD_RULE_FILTER.map((value) => ({ value, label: value === 'all' ? t('btGuardRuleAll') : ruleLabel(t, value) }))

  return (
    <>
      <SettingsSection>
        <SettingsCustomRow className="flex flex-col gap-3">
          <div className="flex flex-wrap items-center gap-2">
            <Select<BtGuardLayer | 'all'>
              value={filter.layer}
              aria-label={t('btGuardColLayer')}
              options={layerOptions}
              className="w-auto min-w-[120px] mobile:flex-1"
              onValueChange={(layer) => setFilter((prev) => ({ ...prev, layer }))}
            />
            <Select<BtGuardRule | 'all'>
              value={filter.rule}
              aria-label={t('btGuardColRule')}
              options={ruleOptions}
              className="w-auto min-w-[120px] mobile:flex-1"
              onValueChange={(rule) => setFilter((prev) => ({ ...prev, rule }))}
            />
            <Input
              value={queryDraft}
              aria-label={t('btGuardSearchPlaceholder')}
              placeholder={t('btGuardSearchPlaceholder')}
              autoComplete="off"
              spellCheck={false}
              className="w-[220px] mobile:w-full"
              onChange={(event) => setQueryDraft(event.target.value)}
            />
            <div className="ml-auto flex flex-wrap items-center gap-2">
              {ids.length > 0 ? (
                <>
                  <span className="tabular text-xs text-muted-foreground">{t('btGuardSelectedCount', { n: ids.length })}</span>
                  <Button variant="outline" disabled={busy} onClick={() => void release(ids)}>
                    {t('btGuardReleaseSelected')}
                  </Button>
                </>
              ) : null}
              <Button variant="outline" disabled={busy} onClick={() => void exportList()}>
                {t('btGuardExport')}
              </Button>
            </div>
          </div>

          {items.length === 0 ? (
            feed.error !== null ? (
              <div className="flex flex-col items-center gap-2">
                <span role="alert" className="text-xs text-destructive">
                  {t('btGuardLoadFailed')}: {feed.error}
                </span>
                <Button variant="outline" onClick={feed.reload}>
                  {t('btGuardReload')}
                </Button>
              </div>
            ) : feed.loading ? (
              <span className="text-xs text-muted-foreground">{t('btGuardLoading')}</span>
            ) : (
              <EmptyState icon={Shield} title={filtered ? t('btGuardEntriesFilterEmpty') : t('btGuardEntriesEmpty')} />
            )
          ) : (
            <>
              <div className="w-full overflow-x-auto rounded-md border border-hairline">
                <div className="desktop:min-w-[860px]">
                  <div className={cn('flex items-center gap-2 border-b border-hairline px-2 py-1 text-caption font-medium text-text-tertiary', COLUMNS)}>
                    <Checkbox
                      checked={allSelected ? true : ids.length > 0 ? 'indeterminate' : false}
                      disabled={selectable.length === 0}
                      aria-label={t('btGuardSelectedCount', { n: selectable.length })}
                      onCheckedChange={() => setSelected(allSelected ? new Set() : new Set(selectable.map((item) => item.id)))}
                    />
                    <span className="truncate mobile:hidden">{t('btGuardColAddress')}</span>
                    <span className="truncate mobile:hidden">{t('btGuardColLayer')}</span>
                    <span className="truncate mobile:hidden">{t('btGuardColAction')}</span>
                    <span className="truncate mobile:hidden">{t('btGuardColRule')}</span>
                    <span className="truncate mobile:hidden">{t('btGuardColReason')}</span>
                    <span className="truncate mobile:hidden">{t('btGuardColRemaining')}</span>
                  </div>
                  <ul>
                    {items.map((entry, index) => (
                      <EntryRow
                        key={entry.id}
                        entry={entry}
                        remainingSecs={remaining[index]}
                        disabled={busy}
                        selected={selected.has(entry.id)}
                        onToggle={() => toggle(entry.id)}
                        onRelease={() => void release([entry.id])}
                        onAllow={() => void allow(entry)}
                      />
                    ))}
                  </ul>
                </div>
              </div>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="tabular text-xs text-muted-foreground">{t('btGuardEntriesTotal', { total: feed.total })}</span>
                {feed.hasMore ? (
                  <Button variant="outline" loading={feed.loadingMore} onClick={feed.loadMore}>
                    {t('btGuardLoadMore', { shown: items.length, total: feed.total })}
                  </Button>
                ) : null}
              </div>
              {feed.error !== null ? (
                <span role="alert" className="text-xs text-destructive">
                  {t('btGuardLoadFailed')}: {feed.error}
                </span>
              ) : null}
            </>
          )}
        </SettingsCustomRow>
      </SettingsSection>

      <AddEntryDialog open={adding} onOpenChange={onAddingChange} onAdded={feed.reload} />
    </>
  )
}
