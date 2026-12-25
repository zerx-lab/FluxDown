// 把 `diagnostics.collect` 的固定标识（CONTRACT §3.10）翻成检查结果与设备信息。取不到的键不显示。
import type { SystemSettingsPage } from "../../../bridge";
import { fmt, type MessageKey, t } from "../../../i18n";
import { onThisPhone } from "../../downloads/actions/files";
import { onAndroid } from "./device";
import { CONTINUE } from "./NotificationsPage";

export type DeviceFacts = Readonly<Record<string, string>>;

/** 能直接解决问题的地方：系统设置里的一页，或应用内的一项设置。 */
export type Fix = { system: SystemSettingsPage } | { page: string; focus?: string };

export interface DeviceCheck {
  id: string;
  title: string;
  /** `idle`：说不上好坏，如还没有询问过的权限。 */
  tone: "success" | "idle" | "busy" | "warning" | "error";
  value: string;
  /** 现在能做什么；没有问题时不给。 */
  hint?: string;
  fix?: Fix;
}

export type Finding = Omit<DeviceCheck, "id" | "title">;

export const isIssue = ({ tone }: DeviceCheck): boolean => tone === "warning" || tone === "error";

/** 剩余空间低于它时提醒。 */
const LOW_BYTES = 1024 ** 3;

function engine({ engine: state }: DeviceFacts): Finding[] {
  if (state === undefined) return [];
  if (state === "live") return [{ tone: "success", value: t("mobileDiagEngineConnected") }];
  if (state === "connecting") return [{ tone: "busy", value: t("appDiagEngineStarting") }];
  if (state === "stale") return [{ tone: "warning", value: t("mobileDiagEngineStaleHint") }];
  const code = state.replace(/^failed:/, "");
  return [{ tone: "error", value: t("appDiagEngineFailed", { code }), hint: t("appDiagEngineFailedHint") }];
}

function storage({ storageWritable, storageFreeBytes }: DeviceFacts): Finding[] {
  if (storageWritable === undefined) return [];
  // 存储页说的是当前主机，连着别的主机时不能跳过去。
  const fix = onAndroid && onThisPhone() ? { page: "storage" } : undefined;
  if (storageWritable === "timeout") {
    const hint = t(onAndroid ? "appDiagStorageSilentHint" : "mobileDiagStorageNotWritableHint");
    return [{ tone: "error", value: t("appDiagStorageSilent"), hint, fix }];
  }
  if (storageWritable === "false") {
    const hint = t(onAndroid ? "appDiagStorageDenied" : "mobileDiagStorageNotWritableHint");
    return [{ tone: "error", value: t("mobileDiagStorageNotWritable"), hint, fix }];
  }
  if (storageFreeBytes === undefined) return [{ tone: "success", value: t("mobileDiagStorageWritableUnknown") }];
  const free = Number(storageFreeBytes);
  const value = t("mobileDiagStorageWritableFree", { free: fmt.bytes(free) });
  return [free < LOW_BYTES ? { tone: "warning", value, hint: t("appDiagStorageLow"), fix } : { tone: "success", value }];
}

const NETWORKS: Readonly<Record<string, MessageKey>> = {
  wifi: "mobileDiagNetWifi",
  cellular: "mobileDiagNetCellular",
  wired: "mobileDiagNetWired",
};

function network(facts: DeviceFacts): Finding[] {
  const kind = facts.network;
  if (kind === undefined) return [];
  if (kind === "none") return [{ tone: "error", value: t("mobileDiagNetNone"), hint: t("mobileDiagNetNoneHint") }];
  const found: Finding[] = [];
  if (facts.networkValidated === "false") {
    found.push({ tone: "warning", value: t("mobileDiagAndNetNoInternet"), hint: t("mobileDiagAndNetNoInternetHint") });
  }
  if (facts.dataSaver === "true") {
    found.push(
      onAndroid
        ? {
            tone: "warning",
            value: t("mobileDiagAndNetDataSaver"),
            hint: t("mobileDiagAndNetDataSaverHint"),
            fix: { system: "app" },
          }
        : { tone: "warning", value: t("mobileDiagNetLowData"), hint: t("mobileDiagNetLowDataHint") },
    );
  }
  if (found.length > 0) return found;
  const name = t(NETWORKS[kind] ?? "mobileDiagNetOther");
  return [{ tone: "success", value: facts.metered === "true" ? `${name} · ${t("mobileDiagNetMetered")}` : name }];
}

function localNetwork({ localNetwork: state }: DeviceFacts): Finding[] {
  if (state === undefined) return [];
  if (state === "granted") return [{ tone: "success", value: t("mobileDiagNotifAllowed") }];
  if (state === "undetermined") return [{ tone: "idle", value: t("mobileDiagNotifUnasked") }];
  return [
    { tone: "warning", value: t("mobileDiagNotifDenied"), hint: t("mobileDiagLocalNetHint"), fix: { system: "app" } },
  ];
}

function notifications({ notifications: state }: DeviceFacts): Finding[] {
  if (state === undefined) return [];
  if (state === "enabled") return [{ tone: "success", value: t("mobileDiagNotifAllowed") }];
  const [value, hint] =
    state === "channelsBlocked"
      ? [t("mobileDiagAndNotifChannelOff"), t("mobileDiagAndNotifChannelOffHint")]
      : [t("mobileDiagNotifDenied"), t("mobileDiagNotifDeniedHint")];
  return [{ tone: "warning", value, hint, fix: { system: "notifications" } }];
}

function background(facts: DeviceFacts, continues: boolean): Finding[] {
  const found: Finding[] = [];
  const saving = facts.powerSave === "true";
  if (onAndroid) {
    if (facts.backgroundRestricted === "true") {
      found.push({
        tone: "error",
        value: t("mobileDiagAndBgRestricted"),
        hint: t("mobileDiagAndBgRestrictedHint"),
        fix: { system: "app" },
      });
    }
    if (facts.batteryUnrestricted === "false") {
      found.push({
        tone: "warning",
        value: t("mobileDiagAndBgOptimized"),
        hint: t("mobileDiagAndBgOptimizedHint"),
        fix: { system: "battery" },
      });
    }
    if (saving) {
      found.push({ tone: "warning", value: t("mobileDiagAndBgPowerSave"), hint: t("mobileDiagAndBgPowerSaveHint") });
    }
    return found.length > 0 ? found : [{ tone: "success", value: t("mobileDiagAndBgUnrestricted") }];
  }
  if (!continues) {
    found.push({
      tone: "warning",
      value: t("mobileDiagBgContinueOff"),
      hint: t("appDiagContinueOff"),
      fix: { page: "notifications", focus: CONTINUE },
    });
  }
  if (facts.backgroundRefresh === "disabled") {
    found.push({
      tone: "warning",
      value: t("mobileDiagBgRefreshOff"),
      hint: t("mobileDiagBgRefreshOffHint"),
      fix: { system: "app" },
    });
  } else if (facts.backgroundRefresh === "restricted") {
    found.push({ tone: "warning", value: t("mobileDiagBgRefreshOff"), hint: t("appDiagRefreshRestricted") });
  }
  if (saving) found.push({ tone: "warning", value: t("mobileDiagBgLowPower"), hint: t("mobileDiagBgLowPowerHint") });
  return found.length > 0 ? found : [{ tone: "success", value: t("mobileDiagBgRefreshOn") }];
}

export interface DeviceCheckGroup {
  id: string;
  title: MessageKey;
  find: (facts: DeviceFacts, continues: boolean) => Finding[];
}

const groups: DeviceCheckGroup[] = [
  { id: "engine", title: "mobileDiagCheckEngine", find: engine },
  { id: "storage", title: "mobileDiagCheckStorage", find: storage },
  { id: "network", title: "mobileDiagCheckNetwork", find: network },
  { id: "localNetwork", title: "mobileDiagCheckLocalNetwork", find: localNetwork },
  { id: "notifications", title: "mobileDiagCheckNotifications", find: notifications },
  { id: "background", title: "mobileDiagCheckBackground", find: background },
];

/** 登记只属于某个域的检查，排在最后。 */
export function registerDeviceCheck(group: DeviceCheckGroup): void {
  groups.push(group);
}

/** 每个方面有几个问题就有几行；没有问题时一行。`continues`：iOS 上「离开应用后继续」是否打开。 */
export function deviceChecks(facts: DeviceFacts, continues: boolean): DeviceCheck[] {
  return groups.flatMap(({ id, title, find }) =>
    find(facts, continues).map((finding, index) => ({ id: `${id}-${index}`, title: t(title), ...finding })),
  );
}

export interface DeviceFact {
  key: string;
  label: string;
  value: string;
}

const yesNo = (value: string): string => t(value === "true" ? "appDiagYes" : "appDiagNo");

/** 安卓按使用频率给应用分的组；数值是系统常量。 */
const BUCKETS: Readonly<Record<string, MessageKey>> = {
  "5": "mobileGeneralBatteryUnrestricted",
  "10": "appDiagBucketActive",
  "20": "appDiagBucketRegular",
  "30": "appDiagBucketFrequent",
  "40": "appDiagBucketRare",
  "45": "appDiagBucketRestricted",
};

const HANDLERS: Readonly<Record<string, MessageKey>> = {
  this: "mobileDiagLinkDeclared",
  ask: "mobileDiagAndLinkAsk",
  missing: "mobileDiagLinkMissing",
};

const named = (names: Readonly<Record<string, MessageKey>>, value: string): string => {
  const key = names[value];
  return key === undefined ? value : t(key);
};

interface FactSpec {
  key: string;
  label: () => string;
  show?: (value: string, facts: DeviceFacts) => string;
}

const FACTS: readonly FactSpec[] = [
  { key: "appVersion", label: () => t("currentVersion"), show: (version) => `v${version}` },
  { key: "app", label: () => t("appDiagPackage") },
  { key: "model", label: () => t("appDiagModel") },
  {
    key: "os",
    label: () => t("settingsGroupSystem"),
    show: (os, { sdk }) => (sdk === undefined ? `iOS ${os}` : `Android ${os} (API ${sdk})`),
  },
  { key: "rom", label: () => t("appDiagBuild") },
  { key: "abi", label: () => t("appDiagCpu") },
  { key: "memoryClassMb", label: () => t("appDiagMemory"), show: (size) => `${size} MB` },
  { key: "lowRam", label: () => t("appDiagLowMemory"), show: yesNo },
  { key: "storageDir", label: () => t("saveDir") },
  { key: "standbyBucket", label: () => t("appDiagBucket"), show: (value) => named(BUCKETS, value) },
  { key: "metered", label: () => t("mobileDiagNetMetered"), show: yesNo },
  { key: "vpn", label: () => "VPN", show: yesNo },
  { key: "ipv4", label: () => "IPv4", show: yesNo },
  { key: "ipv6", label: () => "IPv6", show: yesNo },
  { key: "apkInstaller", label: () => t("appDiagInstaller"), show: (value) => named(HANDLERS, value) },
];

/** 不判断好坏的设备信息。 */
export function deviceFacts(facts: DeviceFacts): DeviceFact[] {
  return FACTS.flatMap(({ key, label, show }) => {
    const value = facts[key];
    return value === undefined || value === "" ? [] : [{ key, label: label(), value: show?.(value, facts) ?? value }];
  });
}
