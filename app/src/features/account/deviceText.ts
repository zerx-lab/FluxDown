// 登录设备的说明文字与图标。
import { fmt, t, translate } from "../../i18n";
import type { CloudDevice } from "../../shared/protocol";
import { devicePresenceKey } from "../../shared/settings";
import type { IconName } from "../../ui";

const PLATFORMS = {
  windows: { key: "accountDevicePlatformWindows", icon: "monitor" },
  macos: { key: "accountDevicePlatformMacos", icon: "laptop" },
  linux: { key: "accountDevicePlatformLinux", icon: "monitor" },
  android: { key: "accountDevicePlatformAndroid", icon: "smartphone" },
  ios: { key: "accountDevicePlatformIos", icon: "smartphone" },
  web: { key: "accountDevicePlatformWeb", icon: "globe" },
} as const satisfies Record<string, { key: string; icon: IconName }>;

const known = (platform: string | null) => PLATFORMS[(platform ?? "").toLowerCase() as keyof typeof PLATFORMS];

/** 认不出的平台原样显示。 */
export function platformText(platform: string | null): string {
  const entry = known(platform);
  return entry === undefined ? (platform ?? "") : t(entry.key);
}

export const platformIcon = (platform: string | null): IconName => known(platform)?.icon ?? "monitor";

export function deviceActivity(at: string): string {
  const time = Date.parse(at);
  return Number.isNaN(time) ? "" : fmt.relative(time / 1000);
}

/** 平台与是否在线；不在线时写最近活跃时间。 */
export function deviceSummary(device: CloudDevice, presenceKnown: boolean): string {
  const online = presenceKnown && device.isOnline;
  const presence = online ? translate(devicePresenceKey(device, presenceKnown)) : t("appAccountDeviceSeen", { time: deviceActivity(device.lastSeenAt) });
  return [platformText(device.platform), presence].filter(Boolean).join(" · ");
}
