// 云功能：配置同步（agent.sync.*，状态来自快照、范围树来自 `agent.sync.scope`）+ 多设备协同在线数。

import { MoreHorizontal, Network, RefreshCw, SlidersHorizontal } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import { useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { CloudConnectionDto, CloudDevice, Entitlements, SyncStatusDto } from '../../../../lib/rpc'
import { cloudPresenceKnown, maxOnlineDevices, onlineDeviceCount } from '../../../../lib/cloud-presence'
import { scopeStore, useSyncStore } from '../../../../lib/syncData'
import { ActionMenu, Badge, Button, Card, Icon, Switch, Tooltip, toast } from '../../../../ui'
import type { MenuEntry } from '../../../../ui'
import { accountErrorKey } from './errorText'
import { SyncBulkDialog } from './SyncBulkDialog'
import type { SyncBulkMode } from './SyncBulkDialog'
import { SyncHistoryDialog } from './SyncHistoryDialog'
import { SyncPendingDialog } from './SyncPendingDialog'
import { SyncScopeDialog } from './SyncScopeDialog'
import { hostDeviceName, scopeSummary } from './syncScope'
import { syncPhase } from './syncPhase'
import { useSyncSubtitle } from './syncSubtitle'

function RowIcon({ icon }: { icon: LucideIcon }) {
  return (
    <div className="flex size-control shrink-0 items-center justify-center rounded-md bg-muted text-muted-foreground coarse:size-11">
      <Icon icon={icon} />
    </div>
  )
}

export function CloudFeaturesCard({
  loggedIn,
  sync,
  devices,
  entitlements,
  disabled,
  connection,
}: {
  loggedIn: boolean
  sync: SyncStatusDto
  devices: readonly CloudDevice[]
  entitlements: Entitlements | undefined
  disabled: boolean
  connection: CloudConnectionDto | undefined
}) {
  const t = useT()
  const active = loggedIn && sync.enabled
  const phase = syncPhase(sync)
  const subtitle = useSyncSubtitle(loggedIn, sync)
  const online = onlineDeviceCount(devices)
  const maxOnline = maxOnlineDevices(entitlements)
  const pendingCount = sync.pendingCount ?? 0
  const scope = useSyncStore(scopeStore, sync, active)
  const hostName = hostDeviceName(devices)
  const [bulk, setBulk] = useState<SyncBulkMode | null>(null)
  const [historyOpen, setHistoryOpen] = useState(false)
  const [pendingOpen, setPendingOpen] = useState(false)
  const [scopeOpen, setScopeOpen] = useState(false)
  const summary = scope.data === null ? null : scopeSummary(scope.data.groups)
  const summaryText =
    summary === null
      ? t('syncScopeDesc')
      : [
          t('syncScopeSummary', { synced: summary.sync, total: summary.sync + summary.mixed + summary.local }),
          summary.mixed > 0 ? t('syncScopeSummaryMixed', { count: summary.mixed }) : null,
          summary.local > 0 ? t('syncScopeSummaryLocal', { count: summary.local }) : null,
        ]
          .filter((part): part is string => part !== null)
          .join(' · ')

  const run = async (action: () => Promise<unknown>) => {
    try {
      await action()
    } catch (error) {
      toast.key(accountErrorKey(error), 'error')
    }
  }

  const toggle = (checked: boolean) => void run(() => (checked ? rpc.agent.sync.enable() : rpc.agent.sync.disable()))

  const menuEntries: MenuEntry[] = [
    { type: 'item', key: 'overwriteCloud', label: t('syncOverwriteCloud'), disabled, onSelect: () => setBulk('overwriteCloud') },
    { type: 'item', key: 'restoreFromCloud', label: t('syncRestoreFromCloud'), disabled, onSelect: () => setBulk('restoreFromCloud') },
    { type: 'separator', key: 'divider' },
    { type: 'item', key: 'history', label: t('syncHistory'), onSelect: () => setHistoryOpen(true) },
  ]

  return (
    <section className="flex flex-col gap-2">
      <div className="flex flex-col gap-0.5">
        <div className="text-sm font-medium text-foreground">{t('accountGroupCloudFeatures')}</div>
        <div className="text-xs text-muted-foreground">{t('accountCloudFeaturesDesc')}</div>
      </div>
      <Card className="flex w-full flex-col [&>*+*]:border-t [&>*+*]:border-hairline">
        <div className="flex items-center gap-3 px-3 py-2">
          <RowIcon icon={RefreshCw} />
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <div className="text-sm font-medium text-foreground">{t('cloudSyncTitle')}</div>
            <div className={phase === 'halted' || phase === 'error' ? 'text-xs text-warning' : 'text-xs text-muted-foreground'}>{subtitle}</div>
            {hostName !== null ? <div className="truncate text-xs text-muted-foreground">{t('syncHostLabel', { name: hostName })}</div> : null}
          </div>
          {active ? (
            <>
              <Button disabled={disabled} onClick={() => void run(() => rpc.agent.sync.now())}>
                {t('cloudSyncNow')}
              </Button>
              <ActionMenu
                title={t('syncMoreActions')}
                entries={menuEntries}
                trigger={
                  <Button variant="ghost" iconOnly aria-label={t('syncMoreActions')} title={t('syncMoreActions')}>
                    <Icon icon={MoreHorizontal} />
                  </Button>
                }
              />
            </>
          ) : null}
          <Tooltip content={loggedIn ? null : t('cloudSyncLoginRequired')}>
            <span>
              <Switch checked={sync.enabled} disabled={disabled || !loggedIn} onCheckedChange={toggle} aria-label={t('cloudSyncTitle')} />
            </span>
          </Tooltip>
        </div>
        {active && sync.pendingGeneration !== undefined ? (
          <div className="flex items-center gap-3 px-3 py-2">
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <div className="text-sm font-medium text-foreground">{t('syncNewContentTitle')}</div>
              <div className="text-xs text-muted-foreground">{t('syncNewContentDesc')}</div>
            </div>
            <Button disabled={disabled} onClick={() => void run(() => rpc.agent.sync.ackGeneration())}>
              {t('syncNewContentConfirm')}
            </Button>
          </div>
        ) : null}
        {active ? (
          <div className="flex items-center gap-3 px-3 py-2">
            <RowIcon icon={SlidersHorizontal} />
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <div className="text-sm font-medium text-foreground">{t('syncScopeEntryTitle')}</div>
              <div className="truncate text-xs text-muted-foreground" title={summaryText}>
                {summaryText}
              </div>
            </div>
            <Button disabled={scope.data === null} onClick={() => setScopeOpen(true)}>
              {t('manage')}
            </Button>
          </div>
        ) : null}
        {active && pendingCount > 0 ? (
          <div className="flex items-center gap-3 px-3 py-2">
            <div className="flex min-w-0 flex-1 items-center gap-2">
              <div className="text-sm font-medium text-foreground">{t('syncPendingTitle')}</div>
              <Badge tone="warning">{pendingCount}</Badge>
            </div>
            <Button disabled={disabled} onClick={() => setPendingOpen(true)}>
              {t('manage')}
            </Button>
          </div>
        ) : null}
        <div className="flex items-center gap-3 px-3 py-2">
          <RowIcon icon={Network} />
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <div className="text-sm font-medium text-foreground">{t('multiDeviceTitle')}</div>
            <div className="text-xs text-muted-foreground">{t('multiDeviceDesc')}</div>
          </div>
          {loggedIn ? (
            <Badge>
              {cloudPresenceKnown(connection, !disabled)
                ? maxOnline === null
                  ? t('devicesOnlineCount', { count: online })
                  : t('devicesOnlineCountOf', { count: online, max: maxOnline })
                : t('devicePresenceUnknown')}
            </Badge>
          ) : null}
        </div>
      </Card>
      <SyncScopeDialog open={active && scopeOpen} scope={scope.data} disabled={disabled} onClose={() => setScopeOpen(false)} />
      <SyncPendingDialog open={pendingOpen} sync={sync} disabled={disabled} onClose={() => setPendingOpen(false)} />
      <SyncHistoryDialog open={historyOpen} sync={sync} disabled={disabled} onClose={() => setHistoryOpen(false)} />
      <SyncBulkDialog mode={bulk} onClose={() => setBulk(null)} />
    </section>
  )
}
