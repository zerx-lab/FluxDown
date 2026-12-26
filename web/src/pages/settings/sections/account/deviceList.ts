import type { TFunction } from '../../../../i18n/types'
import type { CloudDevice } from '../../../../lib/rpc/protocol'

/** 设备卡片默认展示的设备数；更多设备经「管理全部」对话框查看。 */
export const VISIBLE_DEVICE_LIMIT = 5

const PLATFORM_KEYS: Record<string, string> = {
  windows: 'accountDevicePlatformWindows',
  win32: 'accountDevicePlatformWindows',
  macos: 'accountDevicePlatformMacos',
  darwin: 'accountDevicePlatformMacos',
  linux: 'accountDevicePlatformLinux',
  android: 'accountDevicePlatformAndroid',
  ios: 'accountDevicePlatformIos',
  web: 'accountDevicePlatformWeb',
}

/** 平台名本地化；未识别的平台原样显示，缺失为空串。 */
export function platformText(t: TFunction, platform: string | null | undefined): string {
  const raw = platform ?? ''
  const key = PLATFORM_KEYS[raw.trim().toLowerCase()]
  return key ? t(key) : raw
}

/** 名称 / 平台 / 版本任一包含查询词（不区分大小写）；空查询匹配全部。 */
export function matchesDeviceQuery(device: CloudDevice, query: string): boolean {
  const needle = query.trim().toLowerCase()
  if (needle === '') return true
  return [device.name, device.platform, device.appVersion].some((field) => field?.toLowerCase().includes(needle))
}

// 与 crates/account/src/device_list.rs::sorted 保持一致；不修改快照数组。
export function sortedDevices(devices: readonly CloudDevice[], presenceKnown: boolean): CloudDevice[] {
  return [...devices].sort((a, b) => {
    const priority = Number(b.isCurrent) - Number(a.isCurrent)
      || Number(presenceKnown && b.isOnline) - Number(presenceKnown && a.isOnline)
    if (priority !== 0) return priority
    const left = a.name.toLowerCase()
    const right = b.name.toLowerCase()
    return left < right ? -1 : left > right ? 1 : 0
  })
}
