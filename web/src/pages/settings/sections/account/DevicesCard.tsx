// 受信任设备（GPUI devices.rs）：列表 + 重试 + 详情 / 重命名 / 删除（agent.device.*；删除当前设备 = 登出）。
// 卡片只列前几台，其余经「管理全部」对话框（带搜索）查看。

import { Info, Pencil, Power, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { CloudConnectionDto, CloudDevice } from '../../../../lib/rpc'
import { canDisconnectDevice, cloudConnectionLabelKey, cloudPresenceKnown, devicePresenceKey, onlineLimitWaiting } from '../../../../lib/cloud-presence'
import { Badge, Button, ConfirmFooter, Dialog, FieldError, FieldHint, Form, FormField, Icon, Input, confirmDialog, toast } from '../../../../ui'
import { SettingsCustomRow, SettingsSection } from '../../kit'
import { accountErrorKey, REASON_KEYS } from './errorText'
import { matchesDeviceQuery, platformText, sortedDevices, VISIBLE_DEVICE_LIMIT } from './deviceList'
import { EmptyRow, Notice, PresenceDot } from './parts'

function RenameDialog({ device, onClose }: { device: CloudDevice; onClose: () => void }) {
  const t = useT()
  const [name, setName] = useState(device.name)
  const [busy, setBusy] = useState(false)
  const [errorKey, setErrorKey] = useState<string | null>(null)
  const trimmed = name.trim()
  const invalid = trimmed.length < 1 || [...trimmed].length > 64

  const submit = async () => {
    if (busy || invalid) return
    setBusy(true)
    setErrorKey(null)
    try {
      await rpc.agent.device.rename({ id: device.id, name: trimmed })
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
        <FormField label={t('accountDeviceRenameTitle')} htmlFor="account-device-name" {...(invalid && name !== '' ? { error: t('accountDeviceRenameInvalid') } : {})}>
          <Input id="account-device-name" value={name} onChange={(event) => setName(event.target.value)} invalid={invalid && name !== ''} autoFocus />
        </FormField>
        {errorKey ? <FieldError>{t(errorKey)}</FieldError> : null}
        <button type="submit" className="hidden" />
      </Form>
    </Dialog>
  )
}

function formatDate(value: string): string {
  return Number.isNaN(Date.parse(value)) ? '—' : new Date(value).toLocaleString()
}

function DetailDialog({ device, presenceKnown, onClose }: { device: CloudDevice; presenceKnown: boolean; onClose: () => void }) {
  const t = useT()
  const rows: [string, string][] = [
    [t('accountDeviceFieldPlatform'), platformText(t, device.platform) || '—'],
    [t('accountDeviceFieldAppVersion'), device.appVersion ?? '—'],
    [t('accountDeviceFieldLastIp'), device.lastIp ?? '—'],
    [t('accountDeviceFieldCreatedAt'), formatDate(device.createdAt)],
    [t('accountDeviceFieldLastSeenAt'), formatDate(device.lastSeenAt)],
    [t('accountDeviceFieldOnline'), t(devicePresenceKey(device, presenceKnown))],
    [t('accountDeviceFieldId'), device.deviceId],
  ]
  if (device.defaultSaveDir) rows.push([t('accountDeviceFieldSaveDir'), device.defaultSaveDir])
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()} title={device.name || t('accountDeviceDetailTitle')} description={t('accountDeviceDetailTitle')} footer={<ConfirmFooter okLabel={t('close')} cancelLabel={null} onCancel={onClose} onOk={onClose} />}>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-sm">
        {rows.map(([label, value]) => (
          <div key={label} className="contents">
            <dt className="text-muted-foreground">{label}</dt>
            <dd className="min-w-0 break-all text-foreground">{value}</dd>
          </div>
        ))}
      </dl>
    </Dialog>
  )
}

function DeviceRow({ device, disabled, presenceKnown, waiting }: { device: CloudDevice; disabled: boolean; presenceKnown: boolean; waiting: boolean }) {
  const t = useT()
  const [renaming, setRenaming] = useState(false)
  const [detail, setDetail] = useState(false)
  const meta = [t(devicePresenceKey(device, presenceKnown)), platformText(t, device.platform), device.appVersion].filter((part): part is string => Boolean(part)).join(' · ')

  const remove = async () => {
    const description = device.isCurrent
      ? `${t('accountDeviceDeleteConfirmDesc')}\n${t('accountDeviceDeleteCurrentWarning')}`
      : t('accountDeviceDeleteConfirmDesc')
    const ok = await confirmDialog({
      title: t('accountDeviceDeleteConfirmTitle'),
      description,
      intent: 'destructive',
      okLabel: t('accountDeviceDeleteAction'),
    })
    if (!ok) return
    try {
      await rpc.agent.device.delete({ id: device.id })
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
    }
  }

  const disconnect = async () => {
    try {
      await rpc.agent.device.disconnect({ id: device.id })
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
    }
  }

  return (
    <SettingsCustomRow className="flex items-center gap-2 py-2 coarse:min-h-touch">
      <PresenceDot online={presenceKnown && device.isOnline} />
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <div className="flex min-w-0 items-center gap-2">
          <span className="min-w-0 truncate text-sm font-medium text-foreground">{device.name}</span>
          {device.isCurrent ? <Badge tone="accent" className="shrink-0">{t('accountDeviceCurrent')}</Badge> : null}
        </div>
        {meta ? <div className="truncate text-xs text-muted-foreground">{meta}</div> : null}
      </div>
      <div className="flex shrink-0 items-center gap-1">
        {canDisconnectDevice(device, presenceKnown, waiting) ? (
          <Button variant="ghost" iconOnly aria-label={t('accountDeviceDisconnectAction')} title={t('accountDeviceDisconnectAction')} className="text-muted-foreground hover:text-foreground" disabled={disabled} onClick={() => void disconnect()}>
            <Icon icon={Power} size="md" />
          </Button>
        ) : null}
        <Button variant="ghost" iconOnly aria-label={t('accountDeviceDetailTitle')} title={t('accountDeviceDetailTitle')} className="text-muted-foreground hover:text-foreground" onClick={() => setDetail(true)}>
          <Icon icon={Info} size="md" />
        </Button>
        <Button variant="ghost" iconOnly aria-label={t('accountDeviceRenameTitle')} title={t('accountDeviceRenameTitle')} className="text-muted-foreground hover:text-foreground" disabled={disabled} onClick={() => setRenaming(true)}>
          <Icon icon={Pencil} size="md" />
        </Button>
        <Button
          variant="ghost"
          iconOnly
          aria-label={t('accountDeviceDeleteAction')}
          title={t('accountDeviceDeleteAction')}
          className="text-muted-foreground hover:text-destructive"
          disabled={disabled}
          onClick={() => void remove()}
        >
          <Icon icon={Trash2} size="md" />
        </Button>
      </div>
      {detail ? <DetailDialog device={device} presenceKnown={presenceKnown} onClose={() => setDetail(false)} /> : null}
      {renaming ? <RenameDialog device={device} onClose={() => setRenaming(false)} /> : null}
    </SettingsCustomRow>
  )
}

function ManageAllDialog({ devices, disabled, presenceKnown, waiting, onClose }: {
  devices: readonly CloudDevice[]
  disabled: boolean
  presenceKnown: boolean
  waiting: boolean
  onClose: () => void
}) {
  const t = useT()
  const [query, setQuery] = useState('')
  const matched = devices.filter((device) => matchesDeviceQuery(device, query))
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()} title={t('accountDevicesManageAllTitle')} size="lg">
      <div className="flex flex-col gap-3">
        <Input value={query} placeholder={t('accountDevicesSearchHint')} aria-label={t('accountDevicesSearchHint')} onChange={(event) => setQuery(event.target.value)} />
        <FieldHint>{t('accountDevicesManageAll', { count: devices.length })}</FieldHint>
        <div className="max-h-[380px] overflow-y-auto">
          {matched.length === 0 ? (
            <div className="flex justify-center py-4">
              <FieldHint>{t('accountDevicesSearchNoResults')}</FieldHint>
            </div>
          ) : (
            <SettingsSection>
              {matched.map((device) => <DeviceRow key={device.id} device={device} disabled={disabled} presenceKnown={presenceKnown} waiting={waiting} />)}
            </SettingsSection>
          )}
        </div>
      </div>
    </Dialog>
  )
}

/** 卡片组内的状态小标题（样式同分组标题）。 */
function StatusHeading({ title, description }: { title: string; description?: string }) {
  return (
    <div className="flex flex-col gap-0.5 pl-4">
      <div className="text-sm font-semibold text-foreground">{title}</div>
      {description ? <div className="text-xs text-muted-foreground">{description}</div> : null}
    </div>
  )
}

function OnlineLimitNotice({ devices, maxOnline, disabled }: { devices: readonly CloudDevice[]; maxOnline: number | null; disabled: boolean }) {
  const t = useT()
  const occupying = devices.filter((device) => device.isOnline && !device.isCurrent)
  const disconnect = async (device: CloudDevice) => {
    try {
      await rpc.agent.device.disconnect({ id: device.id })
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
    }
  }
  return (
    <div role="status" aria-live="polite" className="flex flex-col gap-2">
      <Notice tone="warning">{maxOnline === null ? t('cloudOnlineLimitNoticeNoMax') : t('cloudOnlineLimitNotice', { max: maxOnline })}</Notice>
      {occupying.length > 0 ? (
        <>
          <div className="px-4 text-xs text-muted-foreground">{t('cloudOnlineLimitListTitle')}</div>
          {occupying.map((device) => (
            <div key={device.id} className="flex items-center justify-between gap-3 px-4">
              <span className="min-w-0 truncate text-sm text-foreground">{device.name}</span>
              <Button disabled={disabled} onClick={() => void disconnect(device)}>
                {t('accountDeviceDisconnectAction')}
              </Button>
            </div>
          ))}
        </>
      ) : null}
    </div>
  )
}

export function DevicesCard({ devices, disabled, connection, maxOnline, onAddDevice }: {
  devices: readonly CloudDevice[]
  disabled: boolean
  connection: CloudConnectionDto | undefined
  maxOnline: number | null
  onAddDevice: () => void
}) {
  const t = useT()
  const [refreshing, setRefreshing] = useState(false)
  const [errorKey, setErrorKey] = useState<string | null>(null)
  const [managing, setManaging] = useState(false)
  const presenceKnown = cloudPresenceKnown(connection, !disabled)
  const waiting = onlineLimitWaiting(connection, !disabled)
  const connectionErrorKey = connection?.lastErrorReason
    ? (REASON_KEYS[connection.lastErrorReason] ?? 'accountErrorNetwork')
    : connection?.lastError ? 'accountErrorNetwork' : null

  const refresh = async () => {
    if (refreshing || disabled) return
    setRefreshing(true)
    setErrorKey(null)
    try {
      if (!presenceKnown) await rpc.agent.remote.reconnect()
      await rpc.agent.device.list()
      toast.key(presenceKnown ? 'accountCloudRefreshDone' : 'cloudConnectionRetryStarted', 'success')
    } catch (error) {
      setErrorKey(accountErrorKey(error))
    } finally {
      setRefreshing(false)
    }
  }

  const sorted = sortedDevices(devices, presenceKnown)

  return (
    <>
      <SettingsSection
        bare
        title={t('accountDevicesTitle')}
        subtitle={t('accountDevicesDesc')}
        action={
          <>
            <Button disabled={disabled} onClick={onAddDevice}>
              {t('addDeviceEntry')}
            </Button>
            <Button disabled={disabled} loading={refreshing} onClick={() => void refresh()}>
              {t(presenceKnown ? 'accountDevicesRetry' : 'cloudConnectionRetry')}
            </Button>
          </>
        }
      >
        <div className="flex flex-col gap-2" role="status" aria-live="polite">
          <StatusHeading title={t(cloudConnectionLabelKey(connection, !disabled))} description={t('cloudConnectionStatusHint')} />
          {!disabled && connectionErrorKey && !waiting ? <StatusHeading title={t(connectionErrorKey)} /> : null}
        </div>
        {waiting ? <OnlineLimitNotice devices={devices} maxOnline={maxOnline} disabled={disabled} /> : null}
        {errorKey ? <FieldError>{t(errorKey)}</FieldError> : null}
        <SettingsSection>
          {sorted.length === 0 ? <EmptyRow>{t('accountDevicesEmpty')}</EmptyRow> : null}
          {sorted.slice(0, VISIBLE_DEVICE_LIMIT).map((device) => <DeviceRow key={device.id} device={device} disabled={disabled} presenceKnown={presenceKnown} waiting={waiting} />)}
          {sorted.length > VISIBLE_DEVICE_LIMIT ? (
            <SettingsCustomRow className="flex justify-center py-1">
              <Button variant="ghost" className="text-accent-text" onClick={() => setManaging(true)}>
                {t('accountDevicesManageAll', { count: sorted.length })}
              </Button>
            </SettingsCustomRow>
          ) : null}
        </SettingsSection>
      </SettingsSection>
      {managing ? <ManageAllDialog devices={sorted} disabled={disabled} presenceKnown={presenceKnown} waiting={waiting} onClose={() => setManaging(false)} /> : null}
    </>
  )
}
