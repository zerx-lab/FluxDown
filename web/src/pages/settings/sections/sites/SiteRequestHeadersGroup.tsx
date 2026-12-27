// 附加请求头（crates/settings/src/sections/site_request_headers.rs）：按来源的规则列表；「添加规则」在页标题右侧。

import { Code } from 'lucide-react'
import { useMemo, useState } from 'react'
import { useT } from '../../../../i18n'
import { useConfigValue } from '../../../../lib/rpc'
import { rpcErrorText } from '../../../../lib/rpcErrorText'
import {
  SITE_REQUEST_HEADERS_KEY,
  parseSiteRequestHeaders,
  siteRequestHeadersDraft,
  siteRequestHeadersFields,
} from '../../../../lib/siteRequestHeaders'
import { patchSiteRequestHeaders } from '../../../../lib/siteRequestHeadersWriter'
import type { SiteRequestHeadersRule } from '../../../../lib/siteRequestHeaders'
import { Button, ConfirmFooter, Dialog, EmptyState, FieldError, FormField, Input, Textarea, confirmDialog, toast } from '../../../../ui'
import { SettingsCustomRow, SettingsSection } from '../../kit'

function useRules() {
  const raw = useConfigValue(SITE_REQUEST_HEADERS_KEY)
  const list = useMemo(() => parseSiteRequestHeaders(raw), [raw])
  return { raw, list }
}

/** 页标题右侧的「添加规则」。 */
export function AddSiteHeadersRuleButton({ disabled }: { disabled: boolean }) {
  const t = useT()
  const { list } = useRules()
  const [adding, setAdding] = useState(false)
  return (
    <>
      <Button variant="primary" disabled={disabled || !list} onClick={() => setAdding(true)}>
        {t('proxyRulesAdd')}
      </Button>
      {adding ? <RuleDialog rule={null} disabled={disabled || !list} onClose={() => setAdding(false)} /> : null}
    </>
  )
}

export function SiteRequestHeadersGroup({ disabled }: { disabled: boolean }) {
  const t = useT()
  const { raw, list } = useRules()
  const [editing, setEditing] = useState<SiteRequestHeadersRule | null>(null)
  const [deleting, setDeleting] = useState(false)
  if (raw === undefined) return null

  const remove = async (rule: SiteRequestHeadersRule) => {
    const confirmed = await confirmDialog({
      title: t('delete'), description: rule.origin, intent: 'destructive', okLabel: t('delete'),
    })
    if (!confirmed) return
    setDeleting(true)
    try {
      await patchSiteRequestHeaders(rule.origin, null)
    } catch (error) {
      toast.error(rpcErrorText(error, t))
    } finally {
      setDeleting(false)
    }
  }

  return (
    <SettingsSection subtitle={t('setSubSiteHeadersNote')}>
      <SettingsCustomRow>
        {!list ? (
          <FieldError>{t('siteRequestHeadersInvalid')}</FieldError>
        ) : list.length === 0 ? (
          <EmptyState icon={Code} title={t('setRulesEmpty')} description={t('setSiteHeadersEmptyDesc')} />
        ) : (
          <ul className="flex flex-col [&>*+*]:border-t [&>*+*]:border-hairline">
            {list.map((rule) => (
              <li key={rule.origin} className="flex flex-wrap items-center gap-2 py-1">
                <span className="min-w-0 flex-1 basis-40 truncate font-mono text-sm" title={rule.origin}>{rule.origin}</span>
                <div className="ml-auto flex shrink-0 gap-1">
                  <Button variant="ghost" disabled={disabled || deleting} onClick={() => setEditing(rule)}>
                    {t('menuEdit')}
                  </Button>
                  <Button variant="ghost" className="text-destructive" disabled={disabled || deleting} onClick={() => void remove(rule)}>
                    {t('delete')}
                  </Button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </SettingsCustomRow>
      {editing ? <RuleDialog rule={editing} disabled={disabled || !list} onClose={() => setEditing(null)} /> : null}
    </SettingsSection>
  )
}

function RuleDialog({ rule, disabled, onClose }: {
  rule: SiteRequestHeadersRule | null
  disabled: boolean
  onClose: () => void
}) {
  const t = useT()
  const [fields, setFields] = useState(() => siteRequestHeadersFields(rule))
  const [error, setError] = useState('')
  const [saving, setSaving] = useState(false)
  const change = (key: keyof typeof fields, value: string) => {
    setFields((current) => ({ ...current, [key]: value }))
    setError('')
  }
  const save = async () => {
    if (saving || disabled) return
    const draft = siteRequestHeadersDraft(fields.origin, fields.referer, fields.extra)
    if (!draft) {
      setError(t('siteRequestHeadersInvalid'))
      return
    }
    setSaving(true)
    setError('')
    try {
      await patchSiteRequestHeaders(rule?.origin ?? null, draft)
      onClose()
    } catch (error) {
      setError(rpcErrorText(error, t))
    } finally {
      setSaving(false)
    }
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => { if (!open && !saving) onClose() }}
      title={t(rule ? 'siteRequestHeadersTitle' : 'siteRequestHeadersAdd')}
      footer={<ConfirmFooter okLabel={t('confirm')} okDisabled={disabled || saving} loading={saving} onCancel={onClose} onOk={() => void save()} />}
    >
      <form className="flex flex-col gap-4" onSubmit={(event) => { event.preventDefault(); void save() }}>
        <FormField label={t('siteRequestHeadersOrigin')} htmlFor="site-request-headers-origin">
          <Input id="site-request-headers-origin" className="font-mono" inputMode="url" autoCapitalize="off" autoCorrect="off" spellCheck={false}
            placeholder="https://files.example.net" disabled={saving} value={fields.origin} onChange={(event) => change('origin', event.target.value)} />
        </FormField>
        <FormField label={t('siteRequestHeadersReferer')} htmlFor="site-request-headers-referer">
          <Input id="site-request-headers-referer" className="font-mono" inputMode="url" autoCapitalize="off" autoCorrect="off" spellCheck={false}
            placeholder="https://www.example.com/" disabled={saving} value={fields.referer} onChange={(event) => change('referer', event.target.value)} />
        </FormField>
        <FormField label={t('siteRequestHeadersExtra')} hint={t('siteRequestHeadersExtraHint')} htmlFor="site-request-headers-extra">
          <Textarea id="site-request-headers-extra" className="font-mono" rows={4} autoCapitalize="off" autoCorrect="off" spellCheck={false}
            disabled={saving} value={fields.extra} onChange={(event) => change('extra', event.target.value)} />
        </FormField>
        {error ? <FieldError>{error}</FieldError> : null}
      </form>
    </Dialog>
  )
}
