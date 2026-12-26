// 默认 User-Agent 行与按网站设置 User-Agent 子页（crates/settings/src/sections/site_user_agent_rules.rs）：
// 规则按序匹配第一条；「添加规则」在页标题右侧。

import { ArrowDown, ArrowUp, Globe, Pencil, Trash2 } from 'lucide-react'
import { useId, useMemo, useState } from 'react'
import { useT } from '../../../../i18n'
import { RpcError, useAgent, useConfigValue } from '../../../../lib/rpc'
import { rpcErrorText } from '../../../../lib/rpcErrorText'
import { daemonSyncKey } from '../../../../lib/settingsCatalog'
import { parseSiteUserAgentRules, SITE_USER_AGENT_RULES_KEY } from '../../../../lib/siteUserAgentRules'
import { editSiteUserAgentRules } from '../../../../lib/siteUserAgentRulesWriter'
import type { SiteUserAgentRule } from '../../../../lib/siteUserAgentRules'
import { Button, ConfirmFooter, Dialog, EmptyState, FieldError, FormField, Icon, Input, Switch, confirmDialog, toast } from '../../../../ui'
import { SettingsCustomRow, SettingsRow, WIDTH_CONTROL, settingText, setDaemon, useDaemonValue, useSettingsReadOnly } from '../../kit'
import { UserAgentPresetControl } from '../../../userAgent/UserAgentPresetControl'

const UA_KEY = 'global_user_agent'

export function UserAgentRow() {
  const t = useT()
  const current = useDaemonValue(UA_KEY)
  return (
    <SettingsRow {...settingText(t, 'UserAgent')} syncKey={daemonSyncKey(UA_KEY)}>
      <div className={WIDTH_CONTROL}>
        <UserAgentPresetControl value={current} onChange={(value) => setDaemon(UA_KEY, value)} allowSave={false} defaultLabelKey="userAgentPresetDefault" inputPlaceholderKey="userAgentPlaceholder" />
      </div>
    </SettingsRow>
  )
}

const MAX_SITE_USER_AGENT_RULES = 200
const EMPTY_RULE: SiteUserAgentRule = { domain: '', includeSubdomains: false, userAgent: '' }

interface RuleEditor {
  /** `null` = 新增。 */
  index: number | null
  /** 打开时的规则列表：按下标改动时的比对基准。 */
  baseline: readonly SiteUserAgentRule[]
}

function useRules() {
  const raw = useConfigValue(SITE_USER_AGENT_RULES_KEY)
  const rules = useMemo(() => parseSiteUserAgentRules(raw), [raw])
  const readOnly = useSettingsReadOnly()
  const daemonConnected = useAgent((snapshot) => snapshot.daemonConnected, false)
  return { raw, rules, unavailable: readOnly || !daemonConnected || raw === undefined }
}

/** 写回规则列表；返回空串表示成功，否则为错误文案。 */
function useRuleWriter() {
  const t = useT()
  const [busy, setBusy] = useState(false)
  const write = async (baseline: readonly SiteUserAgentRule[] | null, edit: (list: SiteUserAgentRule[]) => SiteUserAgentRule[]) => {
    setBusy(true)
    try {
      return (await editSiteUserAgentRules(baseline, edit)) ? '' : t('localServiceConflict')
    } catch (failure) {
      return failure instanceof RpcError && failure.is('invalidArgument') ? t('siteUserAgentInvalid') : rpcErrorText(failure, t)
    } finally {
      setBusy(false)
    }
  }
  return { busy, write }
}

function RuleDialog({ editor, onClose }: { editor: RuleEditor; onClose: () => void }) {
  const t = useT()
  const { unavailable } = useRules()
  const { busy, write } = useRuleWriter()
  const [draft, setDraft] = useState<SiteUserAgentRule>(editor.index === null ? EMPTY_RULE : editor.baseline[editor.index])
  const [error, setError] = useState('')
  const domainId = useId()
  const subdomainsId = useId()
  const disabled = unavailable || busy

  const change = (next: Partial<SiteUserAgentRule>) => {
    setError('')
    setDraft((current) => ({ ...current, ...next }))
  }
  const close = () => {
    if (!busy) onClose()
  }
  const save = async () => {
    if (disabled) return
    setError('')
    const { baseline, index } = editor
    const failure = await write(index === null ? null : baseline, (list) => {
      if (index === null) list.push(draft)
      else list[index] = draft
      return list
    })
    if (failure) setError(failure)
    else onClose()
  }

  return (
    <Dialog
      open
      persistent
      modalLocked={busy}
      onOpenChange={(open) => {
        if (!open) close()
      }}
      title={t(editor.index === null ? 'siteUserAgentAdd' : 'siteUserAgentEdit')}
      footer={<ConfirmFooter okLabel={t('proxyRuleSave')} okDisabled={disabled || !draft.domain.trim() || !/[^ \t]/.test(draft.userAgent)} loading={busy} onCancel={close} onOk={() => void save()} />}
    >
      <div className="flex flex-col gap-4">
        <FormField label={t('siteUserAgentDomain')} htmlFor={domainId}>
          <Input id={domainId} value={draft.domain} autoCapitalize="off" autoCorrect="off" spellCheck={false} disabled={disabled} onChange={(event) => change({ domain: event.target.value })} />
        </FormField>
        <label htmlFor={subdomainsId} className="flex items-center gap-2 text-sm">
          <Switch id={subdomainsId} checked={draft.includeSubdomains} disabled={disabled} onCheckedChange={(includeSubdomains) => change({ includeSubdomains })} />
          {t('siteUserAgentSubdomains')}
        </label>
        <FormField label={t('userAgent')}>
          <UserAgentPresetControl value={draft.userAgent} onChange={(userAgent) => change({ userAgent })} allowDefault={false} allowSave={false} forceDisabled={disabled} inputPlaceholderKey="userAgent" />
        </FormField>
        {error ? <FieldError>{error}</FieldError> : null}
      </div>
    </Dialog>
  )
}

/** 页标题右侧的「添加规则」。 */
export function AddSiteUserAgentRuleButton() {
  const t = useT()
  const { rules, unavailable } = useRules()
  const [editor, setEditor] = useState<RuleEditor | null>(null)
  return (
    <>
      <Button
        variant="primary"
        disabled={unavailable || !rules || rules.length >= MAX_SITE_USER_AGENT_RULES}
        onClick={() => {
          if (rules) setEditor({ index: null, baseline: rules })
        }}
      >
        {t('proxyRulesAdd')}
      </Button>
      {editor ? <RuleDialog editor={editor} onClose={() => setEditor(null)} /> : null}
    </>
  )
}

export function SiteUserAgentRulesRow() {
  const t = useT()
  const { raw, rules, unavailable } = useRules()
  const { busy, write } = useRuleWriter()
  const [editor, setEditor] = useState<RuleEditor | null>(null)
  const disabled = unavailable || busy

  const changeList = async (edit: (list: SiteUserAgentRule[]) => SiteUserAgentRule[]) => {
    if (!rules || disabled) return
    const failure = await write(rules, edit)
    if (failure) toast.error(failure)
  }
  const move = (index: number, delta: -1 | 1) => changeList((list) => {
    const [rule] = list.splice(index, 1)
    list.splice(index + delta, 0, rule)
    return list
  })
  const remove = async (index: number) => {
    const rule = rules?.[index]
    if (!rule || disabled) return
    const confirmed = await confirmDialog({
      title: t('delete'), description: rule.domain, intent: 'destructive', okLabel: t('delete'),
    })
    if (!confirmed) return
    await changeList((list) => {
      list.splice(index, 1)
      return list
    })
  }

  const rowKeys = new Map<string, number>()
  if (raw === undefined) return null
  return (
    <SettingsCustomRow>
      {!rules ? <FieldError>{t('siteUserAgentInvalid')}</FieldError> : null}
      {rules?.length === 0 ? <EmptyState icon={Globe} title={t('setRulesEmpty')} description={t('setSiteUaEmptyDesc')} /> : null}
      {rules?.length ? (
        <ol className="flex flex-col [&>*+*]:border-t [&>*+*]:border-hairline">
          {rules.map((rule, index) => {
            const identity = JSON.stringify(rule)
            const occurrence = rowKeys.get(identity) ?? 0
            rowKeys.set(identity, occurrence + 1)
            const site = rule.includeSubdomains ? `${rule.domain} · ${t('siteUserAgentSubdomains')}` : rule.domain
            return (
              <li key={`${identity}:${occurrence}`} className="flex flex-wrap items-center gap-1 py-0.5">
                <div className="min-w-0 flex-1 basis-40">
                  <div className="truncate text-sm text-foreground" title={site}>{site}</div>
                  <div className="truncate whitespace-pre text-xs text-muted-foreground" title={rule.userAgent}>{rule.userAgent}</div>
                </div>
                <div className="ml-auto flex shrink-0 items-center gap-1">
                  <Button variant="ghost" iconOnly aria-label={t('siteUserAgentMoveUp')} title={t('siteUserAgentMoveUp')} disabled={disabled || index === 0} onClick={() => void move(index, -1)}>
                    <Icon icon={ArrowUp} size="md" />
                  </Button>
                  <Button variant="ghost" iconOnly aria-label={t('siteUserAgentMoveDown')} title={t('siteUserAgentMoveDown')} disabled={disabled || index === rules.length - 1} onClick={() => void move(index, 1)}>
                    <Icon icon={ArrowDown} size="md" />
                  </Button>
                  <Button variant="ghost" iconOnly aria-label={t('siteUserAgentEdit')} title={t('siteUserAgentEdit')} disabled={disabled} onClick={() => setEditor({ index, baseline: rules })}>
                    <Icon icon={Pencil} size="md" />
                  </Button>
                  <Button variant="ghost" iconOnly aria-label={t('delete')} title={t('delete')} disabled={disabled} onClick={() => void remove(index)}>
                    <Icon icon={Trash2} size="md" />
                  </Button>
                </div>
              </li>
            )
          })}
        </ol>
      ) : null}
      {editor ? <RuleDialog editor={editor} onClose={() => setEditor(null)} /> : null}
    </SettingsCustomRow>
  )
}
