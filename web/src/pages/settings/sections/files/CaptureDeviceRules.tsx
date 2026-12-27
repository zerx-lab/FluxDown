// 按文件类型选择设备子页（crates/settings/src/sections/capture_device_rules.rs）：规则列表、新增 / 编辑对话框。

import { HardDrive } from 'lucide-react'
import { useMemo, useState } from 'react'
import { useT } from '../../../../i18n'
import { rpcStore, useAgent } from '../../../../lib/rpc'
import type { CloudDevice, LinkDeviceInfo } from '../../../../lib/rpc'
import { Button, Dialog, DialogFooter, EmptyState, Form, FormField, Input, toast } from '../../../../ui'
import { buildRemoteTargets } from '../../../downloads/dialogs/target'
import { DropdownField, SettingsCustomRow, SettingsSection, setPref, usePrefRaw, useSettingsReadOnly } from '../../kit'
import { CAPTURE_DEVICE_RULES_PREF as PREF, editCaptureDeviceRules, normalizeRuleExtensions, parseCaptureDeviceRules } from './captureDeviceRule'
import type { CaptureDeviceRule } from './captureDeviceRule'

const NO_TARGET = '__none__'
const NO_CLOUD: readonly CloudDevice[] = []
const NO_LINKED: readonly LinkDeviceInfo[] = []

/** 规则原文、可选目标设备与写回。 */
function useDeviceRules() {
  const raw = usePrefRaw(PREF)
  const readOnly = useSettingsReadOnly()
  const synchronized = useAgent((snapshot) => snapshot.preferences.values[PREF], undefined)
  const writing = raw !== synchronized
  const cloud = useAgent((snapshot) => snapshot.cloudDevices, NO_CLOUD)
  const linked = useAgent((snapshot) => snapshot.linkedDevices, NO_LINKED)
  const targets = useMemo(() => buildRemoteTargets(cloud, linked, { cloud: false, local: false }, false), [cloud, linked])
  /** 返回是否已写入。 */
  const write = (original: CaptureDeviceRule | null, replacement: string | null): boolean => {
    if (readOnly || writing) return false
    const current = rpcStore.peek().snapshot?.preferences.values[PREF]
    const next = editCaptureDeviceRules(current, original, replacement)
    if (next === null) {
      toast.key('localServiceConflict', 'warning')
      return false
    }
    setPref(PREF, next, { immediate: true })
    return true
  }
  return { raw, readOnly, writing, targets, write }
}

/** 只在打开时挂载，草稿按挂载时的 `original` 初始化。 */
function RuleDialog({ original, onClose }: { original: CaptureDeviceRule | null; onClose: () => void }) {
  const t = useT()
  const { readOnly, writing, targets, write } = useDeviceRules()
  const [extension, setExtension] = useState(original?.extension ?? '')
  const [target, setTarget] = useState(original?.target ?? NO_TARGET)
  const normalized = normalizeRuleExtensions(extension)
  const selected = targets.find((item) => item.value === target)
  const save = () => {
    if (normalized && selected && write(original, `${normalized}=${selected.value}`)) onClose()
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
      title={t(original ? 'captureDeviceRuleEdit' : 'captureDeviceRuleAdd')}
      size="md"
      footer={
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t('cancel')}
          </Button>
          <Button variant="primary" disabled={readOnly || writing || !normalized || !selected} onClick={save}>
            {t('confirm')}
          </Button>
        </DialogFooter>
      }
    >
      <Form className="pb-2">
        <FormField
          label={t('captureDeviceRuleExtension')}
          htmlFor="capture-rule-extension"
          error={extension && !normalized ? t('captureDeviceRuleExtensionInvalid') : undefined}
        >
          <Input id="capture-rule-extension" value={extension} placeholder="jpg, png, webp" disabled={readOnly} autoFocus onChange={(event) => setExtension(event.target.value)} />
        </FormField>
        <FormField label={t('captureDeviceRuleTarget')} hint={targets.length === 0 ? t('captureDeviceRuleNoDevices') : undefined}>
          <DropdownField
            value={selected?.value ?? NO_TARGET}
            options={[
              { value: NO_TARGET, label: t(target === NO_TARGET ? 'captureDeviceRuleTarget' : 'captureRoutingDeviceUnavailable') },
              ...targets.map((item) => ({ value: item.value, label: item.name })),
            ]}
            onValueChange={setTarget}
            disabled={readOnly}
            aria-label={t('captureDeviceRuleTarget')}
            className="mobile:w-full desktop:w-full"
          />
        </FormField>
      </Form>
    </Dialog>
  )
}

/** 页标题右侧的「添加规则」；没有可选设备时不显示。 */
export function AddCaptureRuleButton() {
  const t = useT()
  const { readOnly, writing, targets } = useDeviceRules()
  const [open, setOpen] = useState(false)
  return (
    <>
      {targets.length > 0 ? (
        <Button variant="primary" disabled={readOnly || writing} onClick={() => setOpen(true)}>
          {t('captureDeviceRuleAdd')}
        </Button>
      ) : null}
      {open ? <RuleDialog original={null} onClose={() => setOpen(false)} /> : null}
    </>
  )
}

export function CaptureDeviceRules() {
  const t = useT()
  const { raw, readOnly, writing, targets, write } = useDeviceRules()
  const rules = useMemo(() => parseCaptureDeviceRules(raw), [raw])
  const [editing, setEditing] = useState<CaptureDeviceRule | null>(null)
  return (
    <>
      <SettingsSection subtitle={t('setSubDeviceRulesNote')}>
        <SettingsCustomRow className="flex flex-col gap-2">
          {rules.length === 0 ? (
            <EmptyState
              icon={HardDrive}
              title={t('setRulesEmpty')}
              description={t(targets.length === 0 ? 'captureDeviceRuleNoDevices' : 'setDeviceRulesEmptyDesc')}
              className="py-4"
            />
          ) : (
            <>
              {rules.map((rule) => {
                const device = targets.find((item) => item.value === rule.target)?.name ?? t('captureRoutingDeviceUnavailable')
                return (
                  <div key={rule.index} className="flex items-center gap-2">
                    <div className="flex min-w-0 flex-1 flex-col">
                      <div className="truncate text-sm text-foreground" title={rule.extension}>
                        {rule.extension}
                      </div>
                      <div className="truncate text-xs text-muted-foreground" title={device}>
                        {device}
                      </div>
                    </div>
                    <Button variant="outline" disabled={readOnly || writing || targets.length === 0} onClick={() => setEditing(rule)}>
                      {t('captureDeviceRuleEdit')}
                    </Button>
                    <Button variant="ghost" className="text-destructive" disabled={readOnly || writing} onClick={() => write(rule, null)}>
                      {t('delete')}
                    </Button>
                  </div>
                )
              })}
              {targets.length === 0 ? <p className="text-xs text-muted-foreground">{t('captureDeviceRuleNoDevices')}</p> : null}
            </>
          )}
        </SettingsCustomRow>
      </SettingsSection>
      {editing ? <RuleDialog original={editing} onClose={() => setEditing(null)} /> : null}
    </>
  )
}
