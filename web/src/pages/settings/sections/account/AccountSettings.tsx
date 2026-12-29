// 账户页（GPUI `crates/account`）：未登录 hero → 登录/注册；已登录 profile → 账号与安全 → 受信任设备；
// 始终有已配对设备与云功能，末尾是「推介有奖」子页入口。
// 调试用的「服务器地址」卡片不在 Web 出现。数据全部来自快照 `session / cloudDevices / sync`，无本地副本。

import { CircleUser } from 'lucide-react'
import { useState } from 'react'
import { useT } from '../../../../i18n'
import { useAgent, useConnection, useRpcSelector } from '../../../../lib/rpc'
import { maxOnlineDevices } from '../../../../lib/cloud-presence'
import type { CloudDevice, LinkDeviceInfo, SyncStatusDto } from '../../../../lib/rpc'
import { CAPABILITY_AGENT_COMMUNITY } from '../../../../lib/rpc/protocol'
import type { RpcState } from '../../../../lib/rpc/store'
import { Button, Card } from '../../../../ui'
import { SettingsPage, SettingsSection, SubpageRow, subpageTitle, usePrefBoolean } from '../../kit'
import { ReferralPanel } from '../referral/ReferralSettings'
import { SHOW_REFERRAL_PREF } from '../referral/pref'
import { AddDeviceDialog } from './AddDeviceDialog'
import { CloudFeaturesCard } from './CloudFeaturesCard'
import { CommunityCard } from './CommunityCard'
import { DevicesCard } from './DevicesCard'
import { PairedDevicesCard } from './PairedDevicesCard'
import { LoginDialog, RegisterDialog } from './AuthDialogs'
import { ProfileCard } from './ProfileCard'
import { SecurityCard } from './SecurityCard'

const NO_DEVICES: readonly CloudDevice[] = []
const NO_LINKED: readonly LinkDeviceInfo[] = []
const NO_SYNC: SyncStatusDto = { enabled: false, revision: 0, dirtyKeys: [], lastError: null }

const selectCommunity = (state: RpcState) => state.hello?.capabilities.includes(CAPABILITY_AGENT_COMMUNITY) ?? false

function HeroCard({ disabled }: { disabled: boolean }) {
  const t = useT()
  const [dialog, setDialog] = useState<'login' | 'register' | null>(null)
  return (
    <Card className="flex w-full flex-col items-center p-6 text-center">
      <div className="flex size-14 items-center justify-center rounded-full bg-accent text-accent-text">
        <CircleUser strokeWidth={1.5} className="size-8" />
      </div>
      <div className="mt-4 text-title font-semibold text-foreground">{t('accountLoginDialogTitle')}</div>
      <div className="mt-1 max-w-md text-xs text-muted-foreground">{t('accountHeroSubtitle')}</div>
      <div className="mt-4 flex gap-2">
        <Button variant="primary" disabled={disabled} onClick={() => setDialog('login')}>
          {t('accountLogin')}
        </Button>
        <Button disabled={disabled} onClick={() => setDialog('register')}>
          {t('accountRegister')}
        </Button>
      </div>
      {dialog === 'login' ? <LoginDialog onClose={() => setDialog(null)} /> : null}
      {dialog === 'register' ? <RegisterDialog onClose={() => setDialog(null)} /> : null}
    </Card>
  )
}

export function AccountSettings() {
  const t = useT()
  const session = useAgent((snapshot) => snapshot.session, null)
  const devices = useAgent((snapshot) => snapshot.cloudDevices, NO_DEVICES)
  const linked = useAgent((snapshot) => snapshot.linkedDevices, NO_LINKED)
  const sync = useAgent((snapshot) => snapshot.sync, NO_SYNC)
  const cloudConnection = useAgent((snapshot) => snapshot.cloudConnection, undefined)
  const disabled = useConnection().phase !== 'ready'
  const community = useRpcSelector(selectCommunity)
  // GPUI `build_pages`：「推介有奖」子页 = 已登录 && 设备本地偏好开启。
  const referral = usePrefBoolean(SHOW_REFERRAL_PREF, false) && Boolean(session)
  // 受信任设备卡片里的「添加设备」：对话框挂在页面上，配对途中登出也不会被卸载。
  const [addingDevice, setAddingDevice] = useState(false)

  return (
    <SettingsPage
      title={t('setPageAccount')}
      subpages={referral ? [{ id: 'referral', label: subpageTitle(t, 'Referral'), content: <ReferralPanel /> }] : []}
    >
      {session ? <ProfileCard session={session} disabled={disabled} /> : <HeroCard disabled={disabled} />}
      {session && community ? <CommunityCard key={session.user.id} disabled={disabled} /> : null}
      {session ? <SecurityCard session={session} disabled={disabled} /> : null}
      {session ? <DevicesCard devices={devices} disabled={disabled} connection={cloudConnection} maxOnline={maxOnlineDevices(session.entitlements)} onAddDevice={() => setAddingDevice(true)} /> : null}
      <PairedDevicesCard devices={linked} disabled={disabled} />
      <CloudFeaturesCard loggedIn={session !== null} sync={sync} devices={devices} entitlements={session?.entitlements} disabled={disabled} connection={cloudConnection} />
      {referral ? (
        <SettingsSection>
          <SubpageRow tab="referral" name="Referral" />
        </SettingsSection>
      ) : null}
      {addingDevice ? <AddDeviceDialog onClose={() => setAddingDevice(false)} /> : null}
    </SettingsPage>
  )
}
