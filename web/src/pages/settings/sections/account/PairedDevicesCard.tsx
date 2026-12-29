// 已配对设备（局域网直连）：列表 + 在线探测 + 重命名 + 解除配对；未登录时同时放「添加设备」入口。

import { Pencil } from 'lucide-react'
import { useState } from 'react'
import { useT } from '../../../../i18n'
import type { TFunction } from '../../../../i18n'
import { rpc, useAgent } from '../../../../lib/rpc'
import type { CloudDevice, LinkDeviceInfo } from '../../../../lib/rpc'
import { Badge, Button, ConfirmFooter, Dialog, FieldError, FieldHint, Form, FormField, Icon, Input, confirmDialog, toast } from '../../../../ui'
import { SettingsCustomRow, SettingsSection } from '../../kit'
import { AddDeviceDialog } from './AddDeviceDialog'
import { platformText } from './deviceList'
import { accountErrorKey } from './errorText'
import { EmptyRow, PresenceDot } from './parts'

const NO_CLOUD: readonly CloudDevice[] = []

/** 备注名重命名：留空 = 清除备注名（恢复对方设备名）；非空 1–64 字符。 */
export function RenameLinkDialog({ device, onClose }: { device: LinkDeviceInfo; onClose: () => void }) {
  const t = useT()
  const [name, setName] = useState(device.customName ?? '')
  const [busy, setBusy] = useState(false)
  const [errorKey, setErrorKey] = useState<string | null>(null)
  const trimmed = name.trim()
  const invalid = trimmed !== '' && [...trimmed].length > 64

  const submit = async () => {
    if (busy || invalid) return
    setBusy(true)
    setErrorKey(null)
    try {
      await rpc.agent.link.rename({ fingerprint: device.fingerprint, ...(trimmed !== '' ? { name: trimmed } : {}) })
      onClose()
    } catch (error) {
      setErrorKey(accountErrorKey(error))
      setBusy(false)
    }
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => !open && !busy && onClose()}
      title={t('accountDeviceRenameTitle')}
      modalLocked={busy}
      footer={<ConfirmFooter okLabel={t('confirm')} onCancel={onClose} onOk={() => void submit()} okDisabled={invalid} loading={busy} />}
    >
      <Form onSubmit={() => void submit()}>
        <FormField label={t('accountDeviceRenameTitle')} htmlFor="link-device-name" {...(invalid ? { error: t('accountDeviceRenameInvalid') } : {})}>
          <Input id="link-device-name" value={name} placeholder={device.name} onChange={(event) => setName(event.target.value)} invalid={invalid} autoFocus />
        </FormField>
        <FieldHint>{t('linkedDeviceRenameHint')}</FieldHint>
        {errorKey ? <FieldError>{t(errorKey)}</FieldError> : null}
        <button type="submit" className="hidden" />
      </Form>
    </Dialog>
  )
}

/** 解除配对：确认后调用 `agent.link.remove`；失败 toast。设置页与下载页侧栏共用。 */
export async function confirmRemoveLinkDevice(t: TFunction, device: LinkDeviceInfo): Promise<void> {
  const ok = await confirmDialog({
    title: t('linkedDeviceRemoveTitle'),
    description: t('linkedDeviceRemoveDesc', { name: device.name }),
    intent: 'destructive',
    okLabel: t('linkedDeviceRemove'),
  })
  if (!ok) return
  try {
    await rpc.agent.link.remove({ fingerprint: device.fingerprint })
  } catch (error) {
    toast.key(accountErrorKey(error), 'error')
  }
}

function PairedRow({ device, disabled, sameAccount }: { device: LinkDeviceInfo; disabled: boolean; sameAccount: boolean }) {
  const t = useT()
  const [renaming, setRenaming] = useState(false)
  const status = device.revoked ? 'linkedDeviceRevokedDesc' : disabled ? 'devicePresenceUnknown' : device.online ? 'deviceOnline' : 'deviceOffline'
  const meta = [t(status), platformText(t, device.platform), device.appVersion].filter((part): part is string => Boolean(part)).join(' · ')

  return (
    <SettingsCustomRow className="flex items-center gap-2 py-2 coarse:min-h-touch">
      <PresenceDot online={!disabled && !device.revoked && device.online} />
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
          <span className="min-w-0 truncate text-sm font-medium text-foreground">{device.name}</span>
          {device.revoked ? <Badge tone="accent">{t('linkedDeviceRevokedTag')}</Badge> : null}
          {sameAccount ? <Badge tone="accent">{t('linkedDeviceSameAccountTag')}</Badge> : null}
          {device.grantsControl && !device.revoked ? <Badge tone="accent">{t('linkControlGrantedTag')}</Badge> : null}
        </div>
        <div className="truncate text-xs text-muted-foreground" title={meta}>{meta}</div>
      </div>
      <div className="flex shrink-0 items-center gap-1">
        {device.revoked ? null : (
          <Button variant="ghost" iconOnly aria-label={t('linkedDeviceRename')} title={t('linkedDeviceRename')} className="text-muted-foreground hover:text-foreground" disabled={disabled} onClick={() => setRenaming(true)}>
            <Icon icon={Pencil} size="md" />
          </Button>
        )}
        <Button disabled={disabled} onClick={() => void confirmRemoveLinkDevice(t, device)}>
          {t('linkedDeviceRemove')}
        </Button>
      </div>
      {renaming ? <RenameLinkDialog device={device} onClose={() => setRenaming(false)} /> : null}
    </SettingsCustomRow>
  )
}

export function PairedDevicesCard({ devices, disabled }: { devices: readonly LinkDeviceInfo[]; disabled: boolean }) {
  const cloudDevices = useAgent((snapshot) => snapshot.cloudDevices, NO_CLOUD)
  const cloudIds = new Set(cloudDevices.map((device) => device.deviceId))
  const loggedIn = useAgent((snapshot) => snapshot.session, null) !== null
  const t = useT()
  const sorted = [...devices].sort((a, b) => Number(b.online) - Number(a.online) || a.name.toLowerCase().localeCompare(b.name.toLowerCase()))
  const [adding, setAdding] = useState(false)
  const [refreshing, setRefreshing] = useState(false)

  const refresh = async () => {
    if (refreshing) return
    setRefreshing(true)
    try {
      await rpc.agent.link.refresh()
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
    } finally {
      setRefreshing(false)
    }
  }

  return (
    <>
      <SettingsSection
        title={t('linkedDevicesTitle')}
        subtitle={t('linkedDevicesDesc')}
        action={
          <>
            {loggedIn ? null : (
              <Button disabled={disabled} onClick={() => setAdding(true)}>
                {t('addDeviceEntry')}
              </Button>
            )}
            <Button disabled={disabled} loading={refreshing} onClick={() => void refresh()}>
              {t('linkedDeviceRefresh')}
            </Button>
          </>
        }
      >
        {sorted.length === 0 ? <EmptyRow>{t('linkedDevicesEmpty')}</EmptyRow> : null}
        {sorted.map((device) => (
          <PairedRow key={device.fingerprint} device={device} disabled={disabled} sameAccount={device.cloudDeviceId !== undefined && cloudIds.has(device.cloudDeviceId)} />
        ))}
      </SettingsSection>
      {adding ? <AddDeviceDialog onClose={() => setAdding(false)} /> : null}
    </>
  )
}
