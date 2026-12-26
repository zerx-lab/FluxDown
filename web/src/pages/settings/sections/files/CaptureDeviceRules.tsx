import { useMemo, useState } from 'react'
import { useT } from '../../../../i18n'
import { rpcStore, useAgent } from '../../../../lib/rpc'
import type { CloudDevice, LinkDeviceInfo } from '../../../../lib/rpc'
import { Button, Input, toast } from '../../../../ui'
import { buildRemoteTargets } from '../../../downloads/dialogs/target'
import { DropdownField, SettingsRow, setPref, usePrefRaw, useSettingsReadOnly } from '../../kit'
import { CAPTURE_DEVICE_RULES_PREF as PREF, editCaptureDeviceRules, normalizeRuleExtensions, parseCaptureDeviceRules } from './captureDeviceRule'

const NO_TARGET = '__none__'
const NO_CLOUD: readonly CloudDevice[] = []
const NO_LINKED: readonly LinkDeviceInfo[] = []

type Rule = ReturnType<typeof parseCaptureDeviceRules>[number]

export function CaptureDeviceRules() {
  const t = useT()
  const raw = usePrefRaw(PREF)
  const readOnly = useSettingsReadOnly()
  const synchronized = useAgent((snapshot) => snapshot.preferences.values[PREF], undefined)
  const writing = raw !== synchronized
  const cloud = useAgent((snapshot) => snapshot.cloudDevices, NO_CLOUD)
  const linked = useAgent((snapshot) => snapshot.linkedDevices, NO_LINKED)
  const targets = useMemo(() => buildRemoteTargets(cloud, linked, { cloud: false, local: false }, false), [cloud, linked])
  const [editing, setEditing] = useState<{ original: Rule | null } | null>(null)
  const [extension, setExtension] = useState('')
  const [target, setTarget] = useState(NO_TARGET)
  const rules = useMemo(() => parseCaptureDeviceRules(raw), [raw])
  const normalized = normalizeRuleExtensions(extension)
  const selected = targets.find((item) => item.value === target)
  const write = (original: Rule | null, replacement: string | null) => {
    if (readOnly || writing) return
    const current = rpcStore.peek().snapshot?.preferences.values[PREF]
    const next = editCaptureDeviceRules(current, original, replacement)
    if (next === null) {
      toast.key('localServiceConflict', 'warning')
      return
    }
    setPref(PREF, next, { immediate: true })
    setEditing(null)
  }
  const begin = (original: Rule | null) => {
    setEditing({ original })
    setExtension(original?.extension ?? '')
    setTarget(original?.target ?? NO_TARGET)
  }
  const save = () => {
    if (editing && normalized && selected) write(editing.original, `${normalized}=${selected.value}`)
  }
  return (
    <>
      <SettingsRow
        title={rules.length === 0 ? t('setRulesEmpty') : t('setSubDeviceRules')}
        description={rules.length === 0 ? t('setDeviceRulesEmptyDesc') : undefined}
      >
        <Button variant="outline" onClick={() => begin(null)} disabled={readOnly || writing || targets.length === 0}>{t('captureDeviceRuleAdd')}</Button>
      </SettingsRow>
      {targets.length === 0 ? <p className="text-sm text-muted-foreground">{t('captureDeviceRuleNoDevices')}</p> : null}
      {rules.map((rule) => (
        <SettingsRow key={rule.index} title={rule.extension} description={targets.find((item) => item.value === rule.target)?.name ?? t('captureRoutingDeviceUnavailable')}>
          <div className="flex flex-wrap gap-2">
            <Button variant="outline" disabled={readOnly || writing || targets.length === 0} onClick={() => begin(rule)}>{t('captureDeviceRuleEdit')}</Button>
            <Button variant="outline" disabled={readOnly || writing} onClick={() => write(rule, null)}>{t('delete')}</Button>
          </div>
        </SettingsRow>
      ))}
      {editing !== null ? (
        <>
          <SettingsRow title={t('captureDeviceRuleExtension')} description={extension && !normalized ? t('captureDeviceRuleExtensionInvalid') : undefined}>
            <Input value={extension} aria-label={t('captureDeviceRuleExtension')} placeholder="jpg, png, webp" disabled={readOnly} onChange={(event) => setExtension(event.target.value)} />
          </SettingsRow>
          <SettingsRow title={t('captureDeviceRuleTarget')}>
            <DropdownField value={selected?.value ?? NO_TARGET} options={[
              { value: NO_TARGET, label: t(target === NO_TARGET ? 'captureDeviceRuleTarget' : 'captureRoutingDeviceUnavailable') },
              ...targets.map((item) => ({ value: item.value, label: item.name })),
            ]} onValueChange={setTarget} disabled={readOnly} aria-label={t('captureDeviceRuleTarget')} />
          </SettingsRow>
          <div className="flex justify-end gap-2">
            <Button variant="outline" onClick={() => setEditing(null)}>{t('cancel')}</Button>
            <Button disabled={readOnly || writing || !normalized || !selected} onClick={save}>{t('confirm')}</Button>
          </div>
        </>
      ) : null}
    </>
  )
}
