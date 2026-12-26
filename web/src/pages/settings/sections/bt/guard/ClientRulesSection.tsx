// 设置 › BT › 防吸血 › 客户端规则（crates/settings/src/sections/bt_guard_client_rules.rs）：
// 本机名字规则（可编辑、调序）与云端下发规则（只读，默认收起）。排序：Web 用上移 / 下移按钮。

import { ArrowDown, ArrowUp, Ellipsis, Fingerprint } from 'lucide-react'
import { useMemo, useState } from 'react'
import type { ReactNode } from 'react'
import { useT } from '../../../../../i18n'
import { cn } from '../../../../../lib/cn'
import { MAX_CLIENT_RULES, newClientRule, nextClientRuleId, parseClientRules } from '../../../../../lib/btGuardClientRules'
import { moveClientRule, removeClientRule } from '../../../../../lib/btGuardClientRulesWriter'
import type { ClientRule } from '../../../../../lib/btGuardClientRules'
import type { BtGuardClientRuleDto, BtGuardStateDto } from '../../../../../lib/rpc'
import { toastRpcError } from '../../../../../lib/rpcToast'
import { ActionMenu, Badge, Button, EmptyState, Icon, Tooltip, useIsMobile } from '../../../../../ui'
import type { MenuEntry } from '../../../../../ui'
import { SettingsCustomRow, SettingsSection, useDaemonBool, useDaemonValue } from '../../../kit'
import { actionTone } from './actionTone'
import { ACTION_LABEL, ClientRuleDialog, FIELD_LABEL, OP_LABEL, WHEN_LABEL } from './ClientRuleDialog'

/** 规则摘要：`字段 · 匹配方式` 与匹配内容；动作、生效场景（+ ban 时长）、备注。 */
function RuleSummary({ rule, muted = false }: { rule: BtGuardClientRuleDto; muted?: boolean }) {
  const t = useT()
  return (
    <div className="flex min-w-0 flex-1 basis-40 flex-col gap-0.5">
      <div className="flex min-w-0 items-center gap-1.5">
        <span className="shrink-0 text-xs text-muted-foreground">
          {t(FIELD_LABEL[rule.field])} · {t(OP_LABEL[rule.op])}
        </span>
        <span title={rule.value} className={cn('min-w-0 truncate whitespace-pre font-mono text-sm', muted ? 'text-text-tertiary' : 'text-foreground')}>
          {rule.value}
        </span>
      </div>
      <div className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
        <Badge tone={actionTone(rule.action)} className="shrink-0">
          {t(ACTION_LABEL[rule.action])}
        </Badge>
        <span className="shrink-0">
          {t(WHEN_LABEL[rule.when])}
          {rule.action === 'ban' ? ` · ${t('etaMinutes', { n: rule.banMinutes })}` : ''}
        </span>
        {rule.reason ? (
          <span title={rule.reason} className="min-w-0 truncate">
            {rule.reason}
          </span>
        ) : null}
      </div>
    </div>
  )
}

function LocalRuleRow({
  rule,
  first,
  last,
  onEdit,
  onDelete,
  onMove,
}: {
  rule: ClientRule
  first: boolean
  last: boolean
  onEdit: () => void
  onDelete: () => void
  onMove: (delta: -1 | 1) => void
}) {
  const t = useT()
  const mobile = useIsMobile()
  const entries: MenuEntry[] = [
    { type: 'item', key: 'up', label: t('moveUpAction'), onSelect: () => onMove(-1), disabled: first },
    { type: 'item', key: 'down', label: t('moveDownAction'), onSelect: () => onMove(1), disabled: last },
    { type: 'item', key: 'edit', label: t('btGuardClientRuleEdit'), onSelect: onEdit },
    { type: 'separator', key: 'sep' },
    { type: 'item', key: 'delete', label: t('btGuardClientRuleDelete'), onSelect: onDelete, destructive: true },
  ]
  return (
    <div className="flex flex-wrap items-center gap-x-2 gap-y-1 rounded-md px-2 py-1.5 hover:bg-row-hover">
      <RuleSummary rule={rule} />
      <div className="flex shrink-0 items-center gap-1">
        {mobile ? (
          <ActionMenu
            title={rule.value}
            entries={entries}
            trigger={
              <Button variant="ghost" iconOnly aria-label={t('moreActions')} title={t('moreActions')} className="text-muted-foreground hover:text-foreground">
                <Icon icon={Ellipsis} />
              </Button>
            }
          />
        ) : (
          <>
            <Tooltip content={t('moveUpAction')}>
              <Button variant="ghost" iconOnly className="text-muted-foreground hover:text-foreground" aria-label={t('moveUpAction')} disabled={first} onClick={() => onMove(-1)}>
                <Icon icon={ArrowUp} size="md" />
              </Button>
            </Tooltip>
            <Tooltip content={t('moveDownAction')}>
              <Button variant="ghost" iconOnly className="text-muted-foreground hover:text-foreground" aria-label={t('moveDownAction')} disabled={last} onClick={() => onMove(1)}>
                <Icon icon={ArrowDown} size="md" />
              </Button>
            </Tooltip>
            <Button variant="outline" onClick={onEdit}>
              {t('btGuardClientRuleEdit')}
            </Button>
            <Button variant="outline" className="text-destructive" onClick={onDelete}>
              {t('btGuardClientRuleDelete')}
            </Button>
          </>
        )}
      </div>
    </div>
  )
}

interface EditorState {
  serial: number
  rule: ClientRule
  isNew: boolean
}

/** 卡片内两张名单各自的标题、说明与右侧操作。 */
function ListHeader({ title, description, children }: { title: string; description: string; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-3 px-2">
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="text-sm text-foreground">{title}</span>
        <span className="text-xs text-muted-foreground">{description}</span>
      </div>
      <div className="flex shrink-0 items-center gap-2">{children}</div>
    </div>
  )
}

/** 云端规则列表每次展开的条数。 */
const CLOUD_RULES_PAGE = 10

/** 云端规则只读且可达上百条：默认只显示条数，展开后先显示一页。 */
function CloudRulesRow({ data }: { data: BtGuardStateDto | null }) {
  const t = useT()
  const cloudEnabled = useDaemonBool('bt_guard_cloud_enabled')
  const [open, setOpen] = useState(false)
  const [shown, setShown] = useState(CLOUD_RULES_PAGE)
  const rules = data?.cloudRules ?? []
  const inactive = data !== null && (!cloudEnabled || data.cloud.stale === true)
  return (
    <SettingsCustomRow className="flex flex-col gap-1 px-2">
      <ListHeader title={t('setBtGuardCloudRules')} description={t('setBtGuardCloudRulesDesc')}>
        <span className="text-xs text-muted-foreground">{data === null ? t('btGuardLoading') : t('setValueItems', { n: rules.length })}</span>
        {rules.length > 0 ? (
          <Button variant="outline" aria-expanded={open} onClick={() => setOpen(!open)}>
            {t(open ? 'setCollapse' : 'setView')}
          </Button>
        ) : null}
      </ListHeader>
      {inactive ? <span className="px-2 text-xs text-warning">{t('btGuardCloudRulesInactive')}</span> : null}
      {open ? (
        <>
          {rules.slice(0, shown).map((rule) => (
            <div key={rule.id} className="flex px-2 py-1.5">
              <RuleSummary rule={rule} muted={inactive} />
            </div>
          ))}
          {shown < rules.length ? (
            <div className="flex justify-end px-2 pt-1">
              <Button variant="outline" onClick={() => setShown((count) => count + CLOUD_RULES_PAGE)}>
                {t('btGuardLoadMore', { shown, total: rules.length })}
              </Button>
            </div>
          ) : null}
        </>
      ) : null}
    </SettingsCustomRow>
  )
}

/** `disabled`：总开关关闭；指纹规则为 off 时整组同样停用。 */
export function ClientRulesSection({ data, disabled }: { data: BtGuardStateDto | null; disabled: boolean }) {
  const t = useT()
  const raw = useDaemonValue('bt_guard_client_rules')
  const fingerprintOff = useDaemonValue('bt_guard_rule_fingerprint') === 'off'
  const list = useMemo(() => parseClientRules(raw), [raw])
  const [editor, setEditor] = useState<EditorState | null>(null)

  const write = async (operation: () => Promise<void>) => {
    try {
      await operation()
    } catch (failure) {
      toastRpcError(failure)
    }
  }
  const open = (rule: ClientRule, isNew: boolean) => setEditor((prev) => ({ serial: (prev?.serial ?? 0) + 1, rule, isNew }))

  return (
    <>
      <SettingsSection title={t('setSecGuardClients')} subtitle={t('setSecGuardClientsDesc')} disabled={disabled || fingerprintOff}>
        <SettingsCustomRow className="flex flex-col gap-1 px-2">
          <ListHeader
            title={t('setBtGuardClientRules')}
            description={fingerprintOff ? t('setNeedsNot', { name: t('setBtGuardRuleFingerprint') }) : t('setBtGuardClientRulesDesc')}
          >
            <Button variant="outline" disabled={list.length >= MAX_CLIENT_RULES} onClick={() => open(newClientRule(nextClientRuleId(list)), true)}>
              {t('btGuardClientRuleAdd')}
            </Button>
          </ListHeader>
          {list.length === 0 ? (
            <EmptyState icon={Fingerprint} title={t('btGuardClientRulesEmpty')} />
          ) : (
            list.map((rule, index) => (
              <LocalRuleRow
                key={rule.id}
                rule={rule}
                first={index === 0}
                last={index === list.length - 1}
                onEdit={() => open(rule, false)}
                onDelete={() => void write(() => removeClientRule(rule.id))}
                onMove={(delta) => void write(() => moveClientRule(rule.id, delta))}
              />
            ))
          )}
        </SettingsCustomRow>
        <CloudRulesRow data={data} />
      </SettingsSection>
      {editor ? <ClientRuleDialog key={editor.serial} rule={editor.rule} isNew={editor.isNew} onClose={() => setEditor(null)} /> : null}
    </>
  )
}
