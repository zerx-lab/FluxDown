// 「在此设备同步的范围」：渲染 `agent.sync.scope` 的树（组三态开关 → 设置行 / 集合 → 成员行，带状态徽标）+ 搜索。
// 不含任何硬编码键表：组、项、成员、默认值与状态全部来自 agent（设计 §2.1 / §6）。

import { ChevronDown, ChevronRight } from 'lucide-react'
import { useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { SyncCollectionPolicyDto, SyncScopeDto, SyncScopeGroupDto, SyncScopeItemDto } from '../../../../lib/rpc'
import { RSS_SOURCES_SCOPE } from '../../../../lib/syncMember'
import { Badge, Button, Icon, Input, Switch, Tooltip, toast } from '../../../../ui'
import { accountErrorKey } from './errorText'
import { useSyncToggle } from './SyncPreferDialog'
import type { SyncToggleRequest } from './SyncPreferDialog'
import {
  collectionPolicy,
  filterScope,
  groupLabelKey,
  groupToggleRequest,
  groupToggleState,
  isSwitchable,
  itemBadge,
  itemText,
  unavailableReasonKey,
} from './syncScope'

type Translate = (key: string) => string

function PolicyRow({ label, checked, disabled, onChange }: { label: string; checked: boolean; disabled: boolean; onChange: (checked: boolean) => void }) {
  return (
    <div className="flex items-center gap-3 py-1 pl-24 pr-3">
      <div className="min-w-0 flex-1 break-words text-xs text-muted-foreground">{label}</div>
      <Switch checked={checked} disabled={disabled} onCheckedChange={onChange} aria-label={label} />
    </div>
  )
}

/** 集合的入站 / 删除 / RSS 自动下载策略（设备本地，`agent.sync.setCollectionPolicy`）。 */
function CollectionPolicyRows({ item, disabled }: { item: SyncScopeItemDto; disabled: boolean }) {
  const t = useT()
  const policy = collectionPolicy(item)
  const save = async (next: SyncCollectionPolicyDto) => {
    try {
      await rpc.agent.sync.setCollectionPolicy({ collection: item.key, policy: next })
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
    }
  }
  return (
    <>
      <PolicyRow
        label={t('syncPolicyIncomingAsk')}
        checked={policy.incoming === 'ask'}
        disabled={disabled}
        onChange={(ask) => void save({ ...policy, incoming: ask ? 'ask' : 'auto' })}
      />
      <PolicyRow
        label={t('syncPolicyDeletesKeep')}
        checked={policy.deletes === 'keep'}
        disabled={disabled}
        onChange={(keep) => void save({ ...policy, deletes: keep ? 'keep' : 'follow' })}
      />
      {item.key === RSS_SOURCES_SCOPE ? (
        <PolicyRow
          label={t('syncPolicyRssAutoDownload')}
          checked={policy.rssAutoDownload}
          disabled={disabled}
          onChange={(auto) => void save({ ...policy, rssAutoDownload: auto })}
        />
      ) : null}
    </>
  )
}

function ItemRow({
  item,
  indent,
  expanded,
  onExpand,
  disabled,
  translate,
  onToggle,
}: {
  item: SyncScopeItemDto
  indent: string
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
    <div className={`flex items-center gap-2 py-1.5 pr-3 ${indent}`}>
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

function GroupBlock({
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
  const [open, setOpen] = useState(false)
  const [openCollections, setOpenCollections] = useState<ReadonlySet<string>>(new Set())
  const state = groupToggleState(fullGroup.items)
  const label = t(groupLabelKey(group.id))
  const expanded = open || forceOpen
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
    <div className="flex flex-col">
      <div className="flex items-center gap-2 py-2 pl-12 pr-3">
        <Button variant="ghost" iconOnly aria-expanded={expanded} aria-label={label} onClick={() => setOpen((current) => !current)} className="text-muted-foreground">
          <Icon icon={expanded ? ChevronDown : ChevronRight} />
        </Button>
        <div className="min-w-0 flex-1 truncate text-sm text-foreground" title={label}>
          {label}
        </div>
        {state === 'mixed' ? <Badge>{t('syncScopeMixed')}</Badge> : null}
        <Switch checked={state === 'sync'} disabled={disabled || state === null} onCheckedChange={toggleGroup} aria-label={label} />
      </div>
      {expanded
        ? group.items.map((item) => {
            const isCollection = item.kind === 'collection'
            const collectionOpen = isCollection && (forceOpen || openCollections.has(item.key))
            return (
              <div key={item.key} className="flex flex-col">
                <ItemRow
                  item={item}
                  indent="pl-20"
                  expanded={isCollection ? collectionOpen : undefined}
                  onExpand={isCollection ? () => flip(item.key) : undefined}
                  disabled={disabled}
                  translate={translate}
                  onToggle={onToggle}
                />
                {collectionOpen ? (
                  <>
                    {item.policy !== undefined ? <CollectionPolicyRows item={item} disabled={disabled || !isSwitchable(item)} /> : null}
                    {(item.children ?? []).map((member) => (
                      <ItemRow key={member.key} item={member} indent="pl-28" disabled={disabled} translate={translate} onToggle={onToggle} />
                    ))}
                  </>
                ) : null}
              </div>
            )
          })
        : null}
    </div>
  )
}

export function SyncScopeSection({ scope, disabled }: { scope: SyncScopeDto | null; disabled: boolean }) {
  const t = useT()
  const [query, setQuery] = useState('')
  const { toggle, dialog } = useSyncToggle()
  const translate: Translate = (key) => t(key)
  const searching = query.trim() !== ''
  const groups = scope === null ? [] : filterScope(scope.groups, query, translate)
  return (
    <div className="flex flex-col py-1">
      <div className="flex flex-col gap-0.5 px-3 py-1 pl-14">
        <div className="text-xs font-medium text-foreground">{t('syncScopeTitle')}</div>
        <div className="text-xs text-muted-foreground">{t('syncScopeDesc')}</div>
      </div>
      {scope !== null ? (
        <div className="px-3 py-1 pl-14">
          <Input
            value={query}
            placeholder={t('syncScopeSearch')}
            aria-label={t('syncScopeSearch')}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            onChange={(event) => setQuery(event.target.value)}
          />
        </div>
      ) : null}
      {groups.map((group) => (
        <GroupBlock
          key={group.id}
          group={group}
          fullGroup={scope?.groups.find((full) => full.id === group.id) ?? group}
          forceOpen={searching}
          disabled={disabled}
          translate={translate}
          onToggle={toggle}
        />
      ))}
      {dialog}
    </div>
  )
}
