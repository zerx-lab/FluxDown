// 同步范围编辑器：左侧分组导航（每组带同步状态徽标），右侧所选组的项 / 集合策略 / 成员；顶部搜索跨组过滤。
// 布局对齐 GPUI `crates/account/src/sync_view/editor.rs`；窄屏导航改为顶部横向滚动的分组条。
// 不含任何硬编码键表：组、项、成员、默认值与状态全部来自 agent（设计 §2.1 / §6）。

import { ChevronDown, ChevronRight } from 'lucide-react'
import { useState } from 'react'
import { useT } from '../../../../i18n'
import { cn } from '../../../../lib/cn'
import { rpc } from '../../../../lib/rpc'
import type { SyncCollectionPolicyDto, SyncScopeDto, SyncScopeGroupDto, SyncScopeItemDto } from '../../../../lib/rpc'
import { RSS_SOURCES_SCOPE } from '../../../../lib/syncMember'
import { Badge, Button, Dialog, Icon, Input, Spinner, Switch, Tooltip, confirmDialog, toast } from '../../../../ui'
import { accountErrorKey } from './errorText'
import { useSyncToggle } from './SyncPreferDialog'
import type { SyncToggleRequest } from './SyncPreferDialog'
import {
  GROUP_STATE_BADGES,
  collectionPolicy,
  filterScope,
  groupLabelKey,
  groupToggleRequest,
  groupToggleState,
  hasCredentialsToggle,
  isSwitchable,
  itemBadge,
  itemText,
  unavailableReasonKey,
} from './syncScope'

type Translate = (key: string) => string

/** 详情内的层级缩进（Tailwind 需要静态类名）。 */
const INDENT = ['pl-0', 'pl-6', 'pl-12', 'pl-18'] as const

function indent(depth: number): string {
  return INDENT[Math.min(depth, INDENT.length - 1)] ?? 'pl-0'
}

function PolicyRow({
  label,
  description,
  checked,
  depth,
  disabled,
  onChange,
}: {
  label: string
  description?: string
  checked: boolean
  depth: number
  disabled: boolean
  onChange: (checked: boolean) => void
}) {
  return (
    <div className={cn('flex items-center gap-3 py-1.5', indent(depth))}>
      <div className="min-w-0 flex-1 break-words text-xs text-muted-foreground">
        {label}
        {description !== undefined ? <div className="mt-0.5 text-[11px] opacity-80">{description}</div> : null}
      </div>
      <Switch checked={checked} disabled={disabled} onCheckedChange={onChange} aria-label={label} />
    </div>
  )
}

/** 集合的入站 / 删除 / RSS 自动下载策略（设备本地，`agent.sync.setCollectionPolicy`）。 */
function CollectionPolicyRows({ item, depth, disabled }: { item: SyncScopeItemDto; depth: number; disabled: boolean }) {
  const t = useT()
  const policy = collectionPolicy(item)
  const save = async (next: SyncCollectionPolicyDto) => {
    try {
      await rpc.agent.sync.setCollectionPolicy({ collection: item.key, policy: next })
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
    }
  }
  // 关→开先确认风险；开→关直接保存（agent 清除云端凭据）。
  const changeCredentials = async (on: boolean) => {
    if (on) {
      const ok = await confirmDialog({
        title: t('syncCredentialsConfirmTitle'),
        description: t('syncCredentialsConfirmBody'),
        okLabel: t('syncCredentialsConfirmAction'),
        intent: 'destructive',
      })
      if (!ok) return
    }
    await save({ ...policy, syncCredentials: on })
  }
  return (
    <>
      <PolicyRow
        label={t('syncPolicyIncomingAsk')}
        checked={policy.incoming === 'ask'}
        depth={depth}
        disabled={disabled}
        onChange={(ask) => void save({ ...policy, incoming: ask ? 'ask' : 'auto' })}
      />
      <PolicyRow
        label={t('syncPolicyDeletesKeep')}
        checked={policy.deletes === 'keep'}
        depth={depth}
        disabled={disabled}
        onChange={(keep) => void save({ ...policy, deletes: keep ? 'keep' : 'follow' })}
      />
      {item.key === RSS_SOURCES_SCOPE ? (
        <PolicyRow
          label={t('syncPolicyRssAutoDownload')}
          checked={policy.rssAutoDownload}
          depth={depth}
          disabled={disabled}
          onChange={(auto) => void save({ ...policy, rssAutoDownload: auto })}
        />
      ) : null}
      {hasCredentialsToggle(item.key) ? (
        <PolicyRow
          label={t('syncPolicyCredentials')}
          description={t('syncPolicyCredentialsDesc')}
          checked={policy.syncCredentials}
          depth={depth}
          disabled={disabled}
          onChange={(on) => void changeCredentials(on)}
        />
      ) : null}
    </>
  )
}

/** 集合展开后的内容：策略开关，再列成员。 */
function CollectionBody({
  item,
  depth,
  disabled,
  translate,
  onToggle,
}: {
  item: SyncScopeItemDto
  depth: number
  disabled: boolean
  translate: Translate
  onToggle: (request: SyncToggleRequest) => void
}) {
  return (
    <>
      {item.policy !== undefined ? <CollectionPolicyRows item={item} depth={depth} disabled={disabled || !isSwitchable(item)} /> : null}
      {(item.children ?? []).map((member) => (
        <ItemRow key={member.key} item={member} depth={depth} disabled={disabled} translate={translate} onToggle={onToggle} />
      ))}
    </>
  )
}

function ItemRow({
  item,
  depth,
  expanded,
  onExpand,
  disabled,
  translate,
  onToggle,
}: {
  item: SyncScopeItemDto
  depth: number
  /** 集合项：成员是否展开；其余项为 `undefined`。 */
  expanded?: boolean
  onExpand?: () => void
  disabled: boolean
  translate: Translate
  onToggle: (request: SyncToggleRequest) => void
}) {
  const t = useT()
  const text = itemText(item.key, item.kind, item.label, translate)
  const badge = itemBadge(item)
  const switchable = isSwitchable(item)
  const blockedKey = unavailableReasonKey(item)
  const toggle = (
    <Switch
      checked={item.synced}
      disabled={disabled || !switchable}
      onCheckedChange={() => onToggle({ keys: [item.key], localOnly: item.synced, names: [text] })}
      aria-label={text}
    />
  )
  return (
    <div className={cn('flex items-center gap-2 py-1.5', indent(depth))}>
      {onExpand ? (
        <Button variant="ghost" iconOnly aria-expanded={expanded} aria-label={text} onClick={onExpand} className="-ml-1 text-muted-foreground">
          <Icon icon={expanded ? ChevronDown : ChevronRight} />
        </Button>
      ) : null}
      <div className="flex min-w-0 flex-1 flex-col">
        <div className="truncate text-sm text-foreground" title={text}>
          {text}
        </div>
        {item.lastDevice ? <div className="truncate text-caption text-text-tertiary">{item.lastDevice}</div> : null}
      </div>
      {badge ? <Badge tone={badge.tone}>{t(badge.labelKey)}</Badge> : null}
      {blockedKey ? (
        <Tooltip content={t(blockedKey)}>
          <span>{toggle}</span>
        </Tooltip>
      ) : (
        toggle
      )}
    </div>
  )
}

/** 左侧一组：标题（单行省略）+ 三态徽标；窄屏为横向分组条里的一枚。 */
function GroupNavItem({ group, label, selected, onSelect }: { group: SyncScopeGroupDto; label: string; selected: boolean; onSelect: () => void }) {
  const t = useT()
  const state = groupToggleState(group.items)
  const badge = state === null ? null : GROUP_STATE_BADGES[state]
  return (
    <button
      type="button"
      aria-current={selected ? 'true' : undefined}
      onClick={onSelect}
      className={cn(
        'flex shrink-0 items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-sm transition-colors desktop:w-full',
        selected ? 'bg-nav-selected font-medium text-nav-selected-foreground' : 'text-foreground hover:bg-nav-hover',
      )}
    >
      <span className="min-w-0 flex-1 truncate" title={label}>
        {label}
      </span>
      {badge ? <Badge tone={badge.tone}>{t(badge.labelKey)}</Badge> : null}
    </button>
  )
}

/** 右侧详情：组标题 + 三态徽标 + 整组开关，其下为组内各项。 */
function GroupDetail({
  group,
  fullGroup,
  forceOpen,
  disabled,
  translate,
  onToggle,
}: {
  /** 搜索过滤后的组：只决定渲染哪些行。 */
  group: SyncScopeGroupDto
  /** 未过滤的完整组：组开关的状态与切换范围始终针对整组。 */
  fullGroup: SyncScopeGroupDto
  forceOpen: boolean
  disabled: boolean
  translate: Translate
  onToggle: (request: SyncToggleRequest) => void
}) {
  const t = useT()
  const [openCollections, setOpenCollections] = useState<ReadonlySet<string>>(new Set())
  const state = groupToggleState(fullGroup.items)
  const badge = state === null ? null : GROUP_STATE_BADGES[state]
  const label = t(groupLabelKey(group.id))
  const flip = (key: string) =>
    setOpenCollections((current) => {
      const next = new Set(current)
      if (!next.delete(key)) next.add(key)
      return next
    })
  const toggleGroup = () => {
    const request = groupToggleRequest(fullGroup.items)
    if (request === null) return
    const names = fullGroup.items.filter((item) => request.keys.includes(item.key)).map((item) => itemText(item.key, item.kind, item.label, translate))
    onToggle({ ...request, names })
  }
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col gap-1">
      <div className="flex shrink-0 items-center gap-3 border-b border-hairline pr-3 pb-2">
        <div className="min-w-0 flex-1 truncate text-base font-medium text-foreground" title={label}>
          {label}
        </div>
        {badge ? <Badge tone={badge.tone}>{t(badge.labelKey)}</Badge> : null}
        {state !== null ? <Switch checked={state === 'sync'} disabled={disabled} onCheckedChange={toggleGroup} aria-label={label} /> : null}
      </div>
      {/* 右侧留滚动条通道：叠加式滚动条不压住开关，各项开关与组开关对齐。 */}
      <div className="min-h-0 flex-1 overflow-y-auto pr-3">
        {/* 只含一个集合的分组（RSS / Webhook）：组即集合，详情直接列策略与成员。 */}
        {fullGroup.items.length === 1 && fullGroup.items[0]?.kind === 'collection'
          ? group.items.map((item) => <CollectionBody key={item.key} item={item} depth={0} disabled={disabled} translate={translate} onToggle={onToggle} />)
          : group.items.map((item) => {
              const isCollection = item.kind === 'collection'
              const collectionOpen = isCollection && (forceOpen || openCollections.has(item.key))
              return (
                <div key={item.key} className="flex flex-col">
                  <ItemRow
                    item={item}
                    depth={0}
                    expanded={isCollection ? collectionOpen : undefined}
                    onExpand={isCollection ? () => flip(item.key) : undefined}
                    disabled={disabled}
                    translate={translate}
                    onToggle={onToggle}
                  />
                  {collectionOpen ? <CollectionBody item={item} depth={1} disabled={disabled} translate={translate} onToggle={onToggle} /> : null}
                </div>
              )
            })}
      </div>
    </div>
  )
}

export function SyncScopeDialog({ open, scope, disabled, onClose }: { open: boolean; scope: SyncScopeDto | null; disabled: boolean; onClose: () => void }) {
  const t = useT()
  const [query, setQuery] = useState('')
  const [selected, setSelected] = useState<string | null>(null)
  const { toggle, dialog } = useSyncToggle()
  const translate: Translate = (key) => t(key)
  const searching = query.trim() !== ''
  const groups = scope === null ? [] : filterScope(scope.groups, query, translate)
  const current = groups.find((group) => group.id === selected) ?? groups[0] ?? null
  const fullGroup = (group: SyncScopeGroupDto) => scope?.groups.find((full) => full.id === group.id) ?? group
  return (
    <Dialog open={open} onOpenChange={(next) => !next && onClose()} title={t('syncScopeTitle')} description={t('syncScopeDesc')} size="xl">
      <div className="flex h-full min-h-0 flex-col gap-3 pb-2 desktop:h-[min(60dvh,440px)]">
        <Input
          value={query}
          placeholder={t('syncScopeSearch')}
          aria-label={t('syncScopeSearch')}
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          onChange={(event) => setQuery(event.target.value)}
        />
        {scope === null ? (
          <div className="flex flex-1 justify-center py-6">
            <Spinner />
          </div>
        ) : current === null ? (
          <div className="py-6 text-center text-sm text-muted-foreground">{t('syncScopeNoMatch')}</div>
        ) : (
          <div className="flex min-h-0 flex-1 flex-col gap-3 desktop:flex-row desktop:gap-4">
            <nav
              aria-label={t('syncScopeTitle')}
              className="flex shrink-0 gap-1 overflow-x-auto pb-1 desktop:w-52 desktop:flex-col desktop:overflow-x-hidden desktop:overflow-y-auto desktop:border-r desktop:border-hairline desktop:pr-2 desktop:pb-0"
            >
              {groups.map((group) => (
                <GroupNavItem
                  key={group.id}
                  group={fullGroup(group)}
                  label={t(groupLabelKey(group.id))}
                  selected={group.id === current.id}
                  onSelect={() => setSelected(group.id)}
                />
              ))}
            </nav>
            <GroupDetail
              key={current.id}
              group={current}
              fullGroup={fullGroup(current)}
              forceOpen={searching}
              disabled={disabled}
              translate={translate}
              onToggle={toggle}
            />
          </div>
        )}
      </div>
      {dialog}
    </Dialog>
  )
}
