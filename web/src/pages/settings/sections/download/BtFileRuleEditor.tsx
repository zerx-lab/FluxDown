import { useMemo, useState } from 'react'
import { useT } from '../../../../i18n'
import { useRpcSelector } from '../../../../lib/rpc'
import type { DaemonConfigPatch } from '../../../../lib/rpc/protocol/config'
import { Button, ConfirmFooter, Dialog, FieldError, FormField, Input, Switch } from '../../../../ui'
import { SettingsRow } from '../../kit'
import { ruleEditor, rulePatch, RULE_KEY, type RuleDraft } from './btFileRule'

export function BtFileRuleEditor({ enabled, busy, save }: {
  enabled: boolean
  busy: boolean
  save: (patch: DaemonConfigPatch) => void
}) {
  const t = useT()
  const config = useRpcSelector((state) => state.snapshot?.daemon.config)
  const initial = useMemo(() => config && ruleEditor(config.values[RULE_KEY] ?? '', config.revision), [config])
  const [editor, setEditor] = useState<{ draft: RuleDraft; revision: number }>()
  if (!initial) return null
  if (initial.warning) {
    return <SettingsRow compact title={t('dropRuleTitle')} footer={<FieldError>{t(initial.warning)}</FieldError>} />
  }
  const close = () => setEditor(undefined)
  const draft = editor?.draft
  const result = editor && rulePatch(editor.draft, editor.revision)
  const submit = () => {
    if (!result?.patch || busy) return
    save(result.patch)
    close()
  }
  return (
    <SettingsRow compact title={t(enabled ? 'dropRuleOn' : 'dropRuleOff')}>
      <Button disabled={busy} aria-label={t('dropRuleTitle')} onClick={() => setEditor(initial)}>{t('menuEdit')}</Button>
      {editor && draft && <Dialog open onOpenChange={(next) => { if (!next) close() }} title={t('dropRuleTitle')}
        footer={<ConfirmFooter cancelLabel={t('cancel')} okLabel={t('dropRuleSave')} okDisabled={busy || !result?.patch} onCancel={close} onOk={submit} />}>
        <div className="flex min-w-0 flex-col gap-4 text-sm wrap-anywhere">
          <div className="flex items-center justify-between gap-2">
            {t('dropRuleEnable')}
            <Switch aria-label={t('dropRuleEnable')} checked={draft.enabled}
              onCheckedChange={(enabled) => setEditor({ ...editor, draft: { ...draft, enabled } })} />
          </div>
          <p className="text-xs text-muted-foreground">{t('dropRuleHint')}</p>
          {(['include', 'exclude', 'minimum'] as const).map((key) => (
            <FormField key={key} htmlFor={`drop-rule-${key}`} label={t(key === 'include' ? 'dropRuleInclude' : key === 'exclude' ? 'dropRuleExclude' : 'dropRuleSize')}>
              <Input id={`drop-rule-${key}`} value={draft[key]} spellCheck={false} inputMode={key === 'minimum' ? 'numeric' : 'text'}
                onChange={(event) => setEditor({ ...editor, draft: { ...draft, [key]: event.target.value } })} />
            </FormField>
          ))}
          <div className="flex items-center justify-between gap-2">
            {t('dropRuleKeep')}
            <Switch aria-label={t('dropRuleKeep')} checked={draft.keepSubtitles}
              onCheckedChange={(keepSubtitles) => setEditor({ ...editor, draft: { ...draft, keepSubtitles } })} />
          </div>
          {result?.error && <FieldError>{t(result.error)}</FieldError>}
        </div>
      </Dialog>}
    </SettingsRow>
  )
}
