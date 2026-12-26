// 「按网站设置」子页（crates/settings/src/sections/proxy_rules.rs）：规则列表（含作用范围）与网址查询；
// 「添加规则」在页标题右侧。排序：GPUI 用拖拽抓手；Web 用上移 / 下移按钮（键盘 / 触屏都可用）。

import { ArrowDown, ArrowUp, Ellipsis, Network } from 'lucide-react'
import { useMemo, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { useT } from '../../../../i18n'
import { cn } from '../../../../lib/cn'
import { rpc } from '../../../../lib/rpc'
import { rpcErrorText } from '../../../../lib/rpcErrorText'
import { displayEndpoint, manualEndpoint, parseProxyRules, routeLines } from '../../../../lib/proxyRules'
import { moveRule, removeRule, setRuleEnabled } from '../../../../lib/proxyRulesWriter'
import type { ProxyRule } from '../../../../lib/proxyRules'
import type { ProxyRouteResponse } from '../../../../lib/rpc'
import {
  ActionMenu,
  Badge,
  Button,
  EmptyState,
  Icon,
  Input,
  InputWithAction,
  Switch,
  Tooltip,
  confirmDialog,
  toast,
  useIsMobile,
} from '../../../../ui'
import type { MenuEntry } from '../../../../ui'
import { useDaemonReady } from '../../../downloads/statusbar/widget'
import { SettingsCustomRow, SettingsRow, SettingsSection, settingText, useDaemonValue } from '../../kit'
import { InfoLine } from './InfoLine'
import { ProxyRuleDialog } from './ProxyRuleDialog'

const ACTION_LABEL = {
  direct: 'proxyRuleActionDirect',
  system: 'proxyRuleActionSystem',
  manual: 'proxyRuleActionManual',
} as const

type RouteOutcome = { stamp: string; response: ProxyRouteResponse } | { stamp: string; error: string }

/** 页标题右侧的「添加规则」。 */
export function AddProxyRuleButton() {
  const t = useT()
  const ready = useDaemonReady()
  const raw = useDaemonValue('proxy_rules')
  const [adding, setAdding] = useState(false)
  return (
    <>
      <Button variant="primary" disabled={!ready} onClick={() => setAdding(true)}>
        {t('proxyRulesAdd')}
      </Button>
      {adding ? <ProxyRuleDialog existing={null} list={parseProxyRules(raw)} onClose={() => setAdding(false)} /> : null}
    </>
  )
}

/** 行内小标签。 */
function Tag({ tone, className, children }: { tone?: 'warning'; className?: string; children: ReactNode }) {
  return (
    <Badge {...(tone ? { tone } : {})} className={cn('shrink-0 rounded-sm', className)}>
      {children}
    </Badge>
  )
}

/** 把端点切出来用等宽字体显示。 */
function WithEndpoint({ text, endpoint }: { text: string; endpoint: string }) {
  const at = endpoint === '' ? -1 : text.indexOf(endpoint)
  if (at < 0) return <>{text}</>
  return (
    <>
      {text.slice(0, at)}
      <span className="font-mono">{endpoint}</span>
      {text.slice(at + endpoint.length)}
    </>
  )
}

function RuleRow({
  rule,
  index,
  count,
  manualMissing,
  disabled,
  onMove,
  onEdit,
  onDelete,
  onToggle,
}: {
  rule: ProxyRule
  index: number
  count: number
  manualMissing: boolean
  disabled: boolean
  onMove: (delta: -1 | 1) => void
  onEdit: () => void
  onDelete: () => void
  onToggle: (enabled: boolean) => void
}) {
  const t = useT()
  const mobile = useIsMobile()
  const title = rule.name || rule.pattern
  const actionLabel =
    rule.action === 'custom' ? `${t('proxyRuleActionCustom')} · ${displayEndpoint(rule.proxy)}` : t(ACTION_LABEL[rule.action])
  const first = index === 0
  const last = index === count - 1

  const entries: MenuEntry[] = [
    { type: 'item', key: 'up', label: t('moveUpAction'), onSelect: () => onMove(-1), disabled: disabled || first },
    { type: 'item', key: 'down', label: t('moveDownAction'), onSelect: () => onMove(1), disabled: disabled || last },
    { type: 'item', key: 'edit', label: t('proxyRuleEdit'), onSelect: onEdit, disabled },
    { type: 'separator', key: 'sep' },
    { type: 'item', key: 'delete', label: t('delete'), onSelect: onDelete, destructive: true, disabled },
  ]

  return (
    <div className="flex flex-wrap items-center gap-x-2 gap-y-1 rounded-md px-2 py-1 hover:bg-row-hover">
      <Tooltip content={t('proxyRuleOrder', { index: index + 1 })}>
        <span className="min-w-6 shrink-0 text-center font-mono text-xs tabular-nums text-text-tertiary">{index + 1}</span>
      </Tooltip>
      <Switch checked={rule.enabled} disabled={disabled} aria-label={t('proxyRuleEnabled')} onCheckedChange={onToggle} />
      <div className="flex min-w-0 flex-1 basis-40 flex-col gap-0.5">
        <div className={cn('truncate text-sm', rule.enabled ? 'text-foreground' : 'text-text-tertiary')}>{title}</div>
        <div className={cn('flex min-w-0 items-center gap-2 text-xs', rule.enabled ? 'text-muted-foreground' : 'text-text-tertiary')}>
          <Tag>{t(rule.match === 'regex' ? 'proxyRuleMatchRegexShort' : 'proxyRuleMatchDomain')}</Tag>
          <span className="min-w-0 truncate font-mono">{rule.pattern}</span>
        </div>
      </div>
      <div className="flex min-w-0 items-center gap-1">
        <Tag className={cn('max-w-48 truncate', rule.action !== 'direct' && 'border border-primary bg-transparent text-primary')}>{actionLabel}</Tag>
        {rule.action === 'manual' && manualMissing ? (
          <Tag tone="warning" className="border border-warning bg-transparent">
            {t('proxyNotConfigured')}
          </Tag>
        ) : null}
        {mobile ? (
          <ActionMenu
            title={title}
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
              <Button variant="ghost" iconOnly className="text-muted-foreground hover:text-foreground" aria-label={t('moveUpAction')} disabled={disabled || first} onClick={() => onMove(-1)}>
                <Icon icon={ArrowUp} size="md" />
              </Button>
            </Tooltip>
            <Tooltip content={t('moveDownAction')}>
              <Button variant="ghost" iconOnly className="text-muted-foreground hover:text-foreground" aria-label={t('moveDownAction')} disabled={disabled || last} onClick={() => onMove(1)}>
                <Icon icon={ArrowDown} size="md" />
              </Button>
            </Tooltip>
            <Button variant="outline" disabled={disabled} onClick={onEdit}>
              {t('proxyRuleEdit')}
            </Button>
            <Button variant="ghost" className="text-destructive" disabled={disabled} onClick={onDelete}>
              {t('delete')}
            </Button>
          </>
        )}
      </div>
    </div>
  )
}

export function ProxyRulesGroup() {
  const t = useT()
  const ready = useDaemonReady()
  const disabled = !ready
  const raw = useDaemonValue('proxy_rules')
  const mode = useDaemonValue('proxy_mode')
  const proxyType = useDaemonValue('proxy_type')
  const proxyHost = useDaemonValue('proxy_host')
  const proxyPort = useDaemonValue('proxy_port')
  const list = useMemo(() => parseProxyRules(raw), [raw])
  const manualMissing = manualEndpoint(proxyType, proxyHost, proxyPort) === ''

  const [editing, setEditing] = useState<ProxyRule | null>(null)
  const [url, setUrl] = useState('')
  const [busy, setBusy] = useState(false)
  const [outcome, setOutcome] = useState<RouteOutcome | null>(null)
  const generation = useRef(0)

  const write = async (operation: () => Promise<void>) => {
    try {
      await operation()
    } catch (error) {
      toast.error(rpcErrorText(error, t))
    }
  }

  const confirmDelete = async (rule: ProxyRule) => {
    const ok = await confirmDialog({
      title: t('proxyRuleDeleteConfirm', { name: rule.name || rule.pattern }),
      description: t('proxyRuleDeleteDesc'),
      intent: 'destructive',
      okLabel: t('delete'),
    })
    if (ok) await write(() => removeRule(rule.id))
  }

  // 结果只在 stamp 与当前（模式 + 规则原文）一致时显示：改了规则或模式后旧结果自动隐藏。
  const stamp = `${mode}|${raw}`
  const canCheck = ready && !busy && url.trim() !== ''
  const check = async () => {
    const target = url.trim()
    if (!canCheck || target === '') return
    const sent = stamp
    const mine = ++generation.current
    setBusy(true)
    try {
      const response = await rpc.daemon.config.proxyRoute({ url: target, rules: raw })
      if (mine === generation.current) setOutcome({ stamp: sent, response })
    } catch (error) {
      if (mine === generation.current) setOutcome({ stamp: sent, error: rpcErrorText(error, t) })
    } finally {
      if (mine === generation.current) setBusy(false)
    }
  }

  const shown = outcome && outcome.stamp === stamp ? outcome : null
  const lines = shown && 'response' in shown ? routeLines(t, shown.response) : null
  const endpoint = shown && 'response' in shown ? shown.response.endpoint : ''

  const result = shown ? (
    <div className="flex flex-col gap-0.5 text-xs" aria-live="polite">
      {'error' in shown ? (
        <div className="text-warning">{shown.error}</div>
      ) : lines ? (
        <>
          {lines.title ? (
            <div className={lines.title.tone === 'accent' ? 'text-accent-text' : 'text-muted-foreground'}>{lines.title.text}</div>
          ) : null}
          <div className={lines.detail.tone === 'warning' ? 'text-warning' : 'text-muted-foreground'}>
            <WithEndpoint text={lines.detail.text} endpoint={endpoint} />
          </div>
        </>
      ) : null}
    </div>
  ) : null

  return (
    <>
      <SettingsSection subtitle={t('setSubProxyRulesNote')}>
        <SettingsCustomRow className="flex flex-col gap-0.5 px-2 py-2">
          {list.length === 0 ? (
            <EmptyState icon={Network} title={t('setRulesEmpty')} description={t('proxyRulesEmptyDesc')} />
          ) : (
            list.map((rule, index) => (
              <RuleRow
                key={rule.id || `idx-${index}`}
                rule={rule}
                index={index}
                count={list.length}
                manualMissing={manualMissing}
                disabled={disabled}
                onMove={(delta) => void write(() => moveRule(rule.id, delta))}
                onEdit={() => setEditing(rule)}
                onDelete={() => void confirmDelete(rule)}
                onToggle={(enabled) => void write(() => setRuleEnabled(rule.id, enabled))}
              />
            ))
          )}
        </SettingsCustomRow>
        <InfoLine text={t('proxyRulesScope')} />
      </SettingsSection>
      <SettingsSection>
        <SettingsRow {...settingText(t, 'ProxyRouteTest')} vertical>
          <div className="flex flex-col gap-2">
            <InputWithAction
              input={
                <Input
                  value={url}
                  inputMode="url"
                  autoCapitalize="off"
                  autoCorrect="off"
                  spellCheck={false}
                  aria-label={t('setProxyRouteTest')}
                  placeholder={t('proxyRouteUrlPlaceholder')}
                  disabled={disabled}
                  onChange={(event) => setUrl(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') void check()
                  }}
                />
              }
              action={
                <Button loading={busy} disabled={!canCheck} onClick={() => void check()}>
                  {t(busy ? 'proxyRouteChecking' : 'setActionTest')}
                </Button>
              }
            />
            {result}
          </div>
        </SettingsRow>
      </SettingsSection>
      {editing ? <ProxyRuleDialog existing={editing} list={list} onClose={() => setEditing(null)} /> : null}
    </>
  )
}
