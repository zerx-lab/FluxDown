// 设置 › BT › 检测记录（crates/settings/src/sections/bt_guard_events.rs）：按规则 / 类型筛选，分页追加。
// 宽屏是表格，窄屏每条折行。

import { Shield } from 'lucide-react'
import { useState } from 'react'
import { useT } from '../../../../../i18n'
import { cn } from '../../../../../lib/cn'
import {
  BT_GUARD_EVENT_KIND_FILTER,
  BT_GUARD_RULE_FILTER,
  DEFAULT_EVENT_FILTER,
  EVIDENCE_FACT_KEYS,
  eventsQuery,
  evidenceFacts,
} from '../../../../../lib/btGuard'
import type { EventFilter } from '../../../../../lib/btGuard'
import { rpc } from '../../../../../lib/rpc'
import type { BtGuardEventDto, BtGuardRule } from '../../../../../lib/rpc'
import { Badge, Button, EmptyState, Select, Tooltip, useIsCoarsePointer, useIsMobile } from '../../../../../ui'
import { formatBytes, formatDateTime } from '../../../../downloads/model/task'
import { SettingsCustomRow, SettingsSection, camel, optionalText } from '../../../kit'
import { actionTone } from './actionTone'
import { EvidenceFacts } from './EvidenceFacts'
import { useGuardFeed } from './useGuard'

type Translate = (key: string) => string

/** 宽屏列：时间 / 事件 / 规则 / 模式 / IP 段 / 详情。 */
const COLUMNS = 'desktop:grid desktop:grid-cols-[132px_150px_116px_84px_172px_minmax(0,1fr)]'

/** 事件 kind → 文案；未知 kind 显示原文。 */
function kindLabel(t: Translate, kind: string): string {
  return optionalText(t, `btGuardEventKind${camel(kind)}`) ?? kind
}

function EventRow({ event }: { event: BtGuardEventDto }) {
  const t = useT()
  const mobile = useIsMobile()
  const coarse = useIsCoarsePointer()
  // 触屏与窄屏没有悬停提示，证据直接写在行内。
  const inline = mobile || coarse
  const facts = evidenceFacts(event.detail, formatBytes).map((fact) => `${t(EVIDENCE_FACT_KEYS[fact.id])}: ${fact.value}`)
  const rule = event.rule ? (optionalText(t, `btGuardRule${camel(event.rule)}`) ?? event.rule) : null
  const action = event.action ? (optionalText(t, `btGuardAction${camel(event.action)}`) ?? event.action) : null
  const mode = event.mode ? (optionalText(t, `btGuardMode${camel(event.mode)}`) ?? event.mode) : null
  // 无法解析为证据字段的详情原样显示。
  const raw = facts.length === 0 ? (event.detail ?? '') : ''
  const summary = [action, ...facts, raw].filter((part) => part !== null && part !== '').join(' · ')
  const infoHash = event.infoHash ? `${t('btGuardEvInfoHash')}: ${event.infoHash}` : ''
  const tooltip = [infoHash, action, ...facts, raw].filter((part) => part !== null && part !== '').join('\n')
  const kind = kindLabel(t, event.kind)
  return (
    <li className={cn('flex flex-wrap items-center gap-2 border-b border-hairline px-2 py-1.5 text-sm last:border-b-0 hover:bg-row-hover', COLUMNS)}>
      <span className="tabular truncate text-muted-foreground">{event.at > 0 ? formatDateTime(event.at) : '—'}</span>
      <span title={kind} className="truncate text-foreground">
        {kind}
      </span>
      <span title={rule ?? undefined} className={cn('truncate text-muted-foreground', rule === null && 'mobile:hidden')}>
        {rule ?? '—'}
      </span>
      <span className={cn('min-w-0', mode === null && 'mobile:hidden')}>{mode !== null ? <Badge tone={actionTone(event.mode ?? '')}>{mode}</Badge> : null}</span>
      <span title={event.ipGroup} className={cn('min-w-0 truncate font-mono text-xs text-foreground mobile:break-all mobile:whitespace-normal', event.ipGroup === '' && 'mobile:hidden')}>
        {event.ipGroup}
      </span>
      {inline ? (
        <div className="flex min-w-0 basis-full flex-col gap-1 empty:hidden desktop:col-span-full">
          {action !== null ? <span className="text-xs text-muted-foreground">{action}</span> : null}
          {facts.length > 0 ? <EvidenceFacts evidence={event.detail} /> : raw !== '' ? <span className="whitespace-pre-wrap break-all text-xs text-muted-foreground">{raw}</span> : null}
          {infoHash !== '' ? <span className="break-all text-xs text-text-tertiary">{infoHash}</span> : null}
        </div>
      ) : (
        <Tooltip content={tooltip === '' ? null : <span className="whitespace-pre-line break-words">{tooltip}</span>}>
          <span tabIndex={0} className="min-w-0 truncate text-muted-foreground">
            {summary}
          </span>
        </Tooltip>
      )}
    </li>
  )
}

export function GuardEventsTab() {
  const t = useT()
  const [filter, setFilter] = useState<EventFilter>(DEFAULT_EVENT_FILTER)
  const key = `${filter.rule}|${filter.kind}`
  const feed = useGuardFeed<BtGuardEventDto>((offset, limit) => rpc.daemon.bt.guard.events.list({ ...eventsQuery(filter, 0, limit), offset }), key)
  const filtered = filter.rule !== 'all' || filter.kind !== 'all'
  const { items } = feed

  return (
    <SettingsSection>
      <SettingsCustomRow className="flex flex-col gap-3">
        <div className="flex flex-wrap items-center gap-2">
          <Select<string>
            value={filter.kind}
            aria-label={t('btGuardColKind')}
            options={BT_GUARD_EVENT_KIND_FILTER.map((value) => ({ value, label: value === 'all' ? t('btGuardEventKindAll') : kindLabel(t, value) }))}
            className="w-auto min-w-[120px] mobile:flex-1"
            onValueChange={(kind) => setFilter((prev) => ({ ...prev, kind }))}
          />
          <Select<BtGuardRule | 'all'>
            value={filter.rule}
            aria-label={t('btGuardColRule')}
            options={BT_GUARD_RULE_FILTER.map((value) => ({ value, label: value === 'all' ? t('btGuardRuleAll') : t(`btGuardRule${camel(value)}`) }))}
            className="w-auto min-w-[120px] mobile:flex-1"
            onValueChange={(rule) => setFilter((prev) => ({ ...prev, rule }))}
          />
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
            <EmptyState icon={Shield} title={filtered ? t('btGuardEventsFilterEmpty') : t('btGuardEventsEmpty')} />
          )
        ) : (
          <>
            <div className="w-full overflow-x-auto rounded-md border border-hairline">
              <div className="desktop:min-w-[860px]">
                <div className={cn('border-b border-hairline px-2 py-1 text-caption font-medium text-text-tertiary mobile:hidden desktop:gap-2', COLUMNS)}>
                  <span className="truncate">{t('btGuardColTime')}</span>
                  <span className="truncate">{t('btGuardColKind')}</span>
                  <span className="truncate">{t('btGuardColRule')}</span>
                  <span className="truncate">{t('btGuardColMode')}</span>
                  <span className="truncate">{t('btGuardPeerGroup')}</span>
                  <span className="truncate">{t('btGuardColDetail')}</span>
                </div>
                <ul>
                  {items.map((event) => (
                    <EventRow key={event.id} event={event} />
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
  )
}
