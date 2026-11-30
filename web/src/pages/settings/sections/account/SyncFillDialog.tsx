// 补填缺失的凭据字段（待处理里的 `credentials` 项）：同一张表单既在待处理列表行内展开，也在 RSS / Webhook 页的
// 草稿占位行里以对话框打开。提交走 `agent.sync.acceptPending`，成功后草稿由 agent 建成真正的订阅 / 端点。

import { useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { SyncPendingDto } from '../../../../lib/rpc'
import { Button, Dialog, FormField, Input, toast } from '../../../../ui'
import { accountErrorKey, fillErrorField } from './errorText'
import { PENDING_ACTION_KEYS, acceptParams, canDeclareUrlNoCredentials, credentialValues, fillFieldLabel, keyText, prefillInputs } from './syncScope'
import type { CredentialValues, PendingAction } from './syncScope'

/** 可能是机密的补填字段用密码框（订阅 Cookie / token、Webhook 密钥与请求头）。 */
const SECRET_FIELD = /secret|cookie|token|pass|header|auth|key/i

export function SyncFillForm({
  item,
  busy,
  disabled,
  onSubmit,
  onCancel,
  errorField = null,
}: {
  item: SyncPendingDto
  busy: boolean
  /** 未连上本机服务：只读。 */
  disabled: boolean
  onSubmit: (values: CredentialValues, action: PendingAction) => void
  onCancel: () => void
  /** 上次提交失败指向的字段：高亮该输入框。 */
  errorField?: string | null
}) {
  const t = useT()
  const fields = item.missingFields ?? []
  const [inputs, setInputs] = useState<Record<string, string>>(() => prefillInputs(fields, item.fields))
  const values = credentialValues(fields, inputs)
  const locked = busy || disabled
  return (
    <div className="flex w-full flex-col gap-2 pt-2">
      {fields.map((field) => (
        <FormField key={field} label={fillFieldLabel(item.key, field, t)} htmlFor={`sync-pending-${item.id}-${field}`}>
          <Input
            invalid={errorField === field}
            id={`sync-pending-${item.id}-${field}`}
            type={SECRET_FIELD.test(field) ? 'password' : 'text'}
            value={inputs[field] ?? ''}
            autoCapitalize="off"
            autoCorrect="off"
            autoComplete="off"
            spellCheck={false}
            disabled={locked}
            onChange={(event) => setInputs((current) => ({ ...current, [field]: event.target.value }))}
          />
        </FormField>
      ))}
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="outline" disabled={busy} onClick={onCancel}>
          {t('cancel')}
        </Button>
        {canDeclareUrlNoCredentials(item) ? (
          <Button variant="outline" disabled={locked || values === null} onClick={() => values && onSubmit(values, 'urlHasNoCredentials')}>
            {t(PENDING_ACTION_KEYS.urlHasNoCredentials)}
          </Button>
        ) : null}
        <Button variant="primary" loading={busy} disabled={disabled || values === null} onClick={() => values && onSubmit(values, 'fill')}>
          {t('syncPendingAccept')}
        </Button>
      </div>
    </div>
  )
}

/** 草稿占位行点开的补填对话框；`item` 为空 = 关闭。 */
export function SyncFillDialog({ item, disabled, onClose }: { item: SyncPendingDto | null; disabled: boolean; onClose: () => void }) {
  const t = useT()
  const [busy, setBusy] = useState(false)
  const [errorField, setErrorField] = useState<string | null>(null)

  const submit = async (values: CredentialValues, action: PendingAction) => {
    if (item === null) return
    setBusy(true)
    setErrorField(null)
    try {
      await rpc.agent.sync.acceptPending(acceptParams(item, action, values))
      onClose()
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
      setErrorField(fillErrorField(error))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open={item !== null}
      onOpenChange={(open) => {
        if (!open && !busy) onClose()
      }}
      title={item === null ? '' : keyText(item.key, item.label, t)}
      description={t('syncDraftRowHint')}
      size="md"
      modalLocked={busy}
    >
      {item === null ? null : <SyncFillForm key={item.id} item={item} busy={busy} disabled={disabled} errorField={errorField} onSubmit={(values, action) => void submit(values, action)} onCancel={onClose} />}
    </Dialog>
  )
}
