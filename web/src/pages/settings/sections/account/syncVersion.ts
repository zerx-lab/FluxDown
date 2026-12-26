// 多设备版本不一致提示：同账号其他设备版本高于 / 低于本机时只做告知（GPUI 同名逻辑见 `crates/account`）。

import type { TFunction } from '../../../../i18n/types'
import type { SyncOutdatedDevice } from '../../../../lib/rpc/protocol'

export interface SyncVersionNotice {
  title: string
  desc: string
}

/** 「名称 (版本)」列表；未上报版本的设备用 `syncVersionUnknown`。 */
export function outdatedDevicesText(t: TFunction, devices: readonly SyncOutdatedDevice[]): string {
  return devices.map((device) => `${device.name} (${device.appVersion || t('syncVersionUnknown')})`).join(', ')
}

/** 当前应展示的提示：有更新的设备在前、有过旧设备在后；两者都没有则为空数组。 */
export function syncVersionNotices(
  t: TFunction,
  sync: { newerAppVersion?: string; outdatedDevices?: readonly SyncOutdatedDevice[] },
): SyncVersionNotice[] {
  const notices: SyncVersionNotice[] = []
  if (sync.newerAppVersion) {
    notices.push({
      title: t('syncVersionNewerTitle'),
      desc: t('syncVersionNewerDesc', { version: sync.newerAppVersion }),
    })
  }
  if (sync.outdatedDevices && sync.outdatedDevices.length > 0) {
    notices.push({
      title: t('syncVersionOutdatedTitle'),
      desc: t('syncVersionOutdatedDesc', { devices: outdatedDevicesText(t, sync.outdatedDevices) }),
    })
  }
  return notices
}
