// 假外壳里与主机无关的部分：偏好、文件、权限、系统、更新。
import { BridgeError } from "../error";
import type {
  AppUpdateStatus,
  BrowserEntry,
  HostEventMap,
  HostEventName,
  LaunchParams,
  PermissionName,
  PermissionState,
  PrefValue,
} from "../types";
import type { FakeHandlers } from "./host";
import { GIB } from "./samples";

type DeviceCallName = Exclude<
  keyof FakeHandlers,
  | "session.open"
  | "session.close"
  | "session.retry"
  | "core.invoke"
  | "hostUpdate.open"
  | "hostUpdate.check"
  | "hostUpdate.install"
  | "hostUpdate.cancel"
  | "hostUpdate.close"
  | "hosts.list"
  | "hosts.add"
  | "hosts.update"
  | "hosts.remove"
  | "hosts.setCurrent"
  | "app.ready"
>;

const PIXEL = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";

/** iPhone 上应用自己的文件夹，写法与真外壳报告的相同。 */
const IOS_DOCUMENTS = "/var/mobile/Containers/Data/Application/5C1F0E2A-7B1D-4B0E-9C55-2F6D3A1E8B40/Documents";

/** 这部手机的存储根目录与放下载文件的目录。 */
export function storageOf(platform: LaunchParams["platform"]): { root: string; downloads: string } {
  if (platform === "ios") return { root: IOS_DOCUMENTS, downloads: IOS_DOCUMENTS };
  return { root: "/storage/emulated/0", downloads: "/storage/emulated/0/Download" };
}

export function createDeviceCalls(
  params: LaunchParams,
  emit: <K extends HostEventName>(name: K, data: HostEventMap[K]) => void,
): Pick<FakeHandlers, DeviceCallName> {
  const { root, downloads } = storageOf(params.platform);
  let prefs = { ...params.prefs };
  let clipboard: string | null = null;
  let browserEntry: BrowserEntry = { isDefault: false, icon: false };
  const stagedPlugins = new Set<string>();
  const directories = [`${root}/Download`, `${root}/Movies`, `${root}/Download/FluxDown`];
  const permissions: Record<PermissionName, PermissionState> = {
    notifications: "undetermined",
    allFiles: params.platform === "android" ? "denied" : "unsupported",
    localNetwork: params.platform === "ios" ? "undetermined" : "unsupported",
    batteryUnrestricted: params.platform === "android" ? "denied" : "unsupported",
  };
  let update: AppUpdateStatus = {
    phase: "idle",
    currentVersion: params.appVersion,
    channel: "stable",
    latestVersion: "",
    hasUpdate: false,
    manualReason: null,
    assetName: "",
    assetSize: 0,
    downloadedBytes: 0,
    installPending: false,
    downloadUrl: "",
    releasePageUrl: "",
    notes: [],
    failure: null,
    errorDetail: "",
    checkedAtMs: 0,
    installerClosed: false,
  };

  function writePrefs(changes: Record<string, PrefValue | null>): null {
    prefs = { ...prefs };
    for (const [key, value] of Object.entries(changes)) {
      if (value === null) delete prefs[key];
      else prefs[key] = value;
    }
    emit("prefs.changed", { values: prefs });
    return null;
  }

  /** 应用更新只有 Android 完整版有（CONTRACT §3.9）。 */
  function changeUpdate(patch: Partial<AppUpdateStatus>): AppUpdateStatus {
    if (params.platform !== "android" || params.flavor !== "full") {
      throw new BridgeError("unsupported", "app updates are managed by the store");
    }
    update = { ...update, ...patch };
    if (Object.keys(patch).length > 0) emit("update.changed", update);
    return update;
  }

  return {
    "prefs.set": ({ values }) => writePrefs(values),
    "secure.authenticate": () => ({ ok: true }),
    "locale.set": ({ tag }) => writePrefs({ "mobile.locale": tag }),

    "files.open": () => null,
    "files.openFolder": () => null,
    "files.share": () => ({ completed: true }),
    "files.canOpen": () => ({ file: true, folder: params.platform === "android" }),
    "files.pickDirectory": ({ initial }) => {
      if (params.platform !== "ios") throw new BridgeError("unsupported", "folders are browsed in the app");
      return { path: initial ?? downloads };
    },
    "files.listDirectories": ({ path }) => ({
      path,
      parent: path === root ? null : path.slice(0, path.lastIndexOf("/")),
      entries: directories
        .filter((item) => item.slice(0, item.lastIndexOf("/")) === path)
        .map((item) => ({ name: item.slice(item.lastIndexOf("/") + 1), path: item })),
      access: "ok",
    }),
    "files.createDirectory": ({ parent, name }) => {
      const path = `${parent}/${name}`;
      if (directories.includes(path)) throw new BridgeError("conflict", `${path} already exists`);
      directories.push(path);
      return { path };
    },
    "files.checkDirectory": () => ({ writable: true, needsAccess: false, removable: false, freeBytes: 64 * GIB }),
    "files.storage": () => {
      const onAndroid = params.platform === "android";
      return {
        // Android 的默认目录是应用专属的，与公共下载目录不同；iOS 没有公共下载目录。
        defaultDir: onAndroid ? `${root}/Android/data/com.fluxdown.app/files/Download` : downloads,
        publicDir: onAndroid ? downloads : null,
        volumes: [
          { label: onAndroid ? "内部存储" : params.deviceName, path: root, removable: false, freeBytes: 64 * GIB, totalBytes: 256 * GIB },
        ],
      };
    },
    "files.pickTorrents": () => {
      throw new BridgeError("cancelled", "picker dismissed");
    },
    "files.submitTorrents": ({ tokens }) => ({ created: tokens.map((token) => `t-${token}`), failed: [] }),
    "files.readText": () => {
      throw new BridgeError("cancelled", "picker dismissed");
    },
    "files.exportText": () => ({ completed: true }),
    "export.pickTree": () => ({ uri: "content://tree/primary%3ADownload", label: "Download" }),
    "export.clearTree": () => null,
    "export.retry": () => null,

    "permission.status": ({ name }) => ({ state: permissions[name] }),
    "permission.request": ({ name }) => {
      if (permissions[name] === "undetermined") permissions[name] = "granted";
      return { state: permissions[name] };
    },
    "system.openSettings": () => null,
    "system.openUrl": () => null,
    "system.leave": () => null,
    "system.keepAwake": () => null,
    "system.background": () => ({
      continuedProcessing: params.platform === "ios",
      promoted: params.platform === "android" ? "on" : "unsupported",
      restricted: false,
    }),
    "tile.request": () => ({ result: params.platform === "android" ? "added" : "unsupported" }),
    "clipboard.read": () => ({ text: clipboard }),
    "clipboard.write": ({ text }) => {
      clipboard = text;
      return null;
    },

    "capture.done": () => null,
    "notify.test": () => ({ delivered: permissions.notifications === "granted" }),

    "update.status": () => changeUpdate({}),
    "update.check": () => changeUpdate({ phase: "upToDate", latestVersion: params.appVersion, checkedAtMs: Date.now() }),
    "update.download": () => changeUpdate({ phase: "ready", downloadedBytes: update.assetSize }),
    "update.cancel": () => changeUpdate({ phase: "available", downloadedBytes: 0 }),
    "update.install": ({ confirmed }) => (confirmed ? { result: "handedOff" } : { result: "needsConfirm", activeDownloads: 2 }),
    "update.setChannel": ({ channel }) => changeUpdate({ channel }),
    "update.skip": () => {
      changeUpdate({ phase: "idle", hasUpdate: false });
      return null;
    },

    "lan.browse.start": () => {
      emit("lan.found", { devices: [{ name: "书房 NAS", address: "192.168.1.20:17800", fingerprint: null }], error: null });
      return null;
    },
    "lan.browse.stop": () => null,
    "image.pickAvatar": () => ({ token: "avatar-1", dataUrl: PIXEL, width: 1, height: 1 }),
    "image.avatarData": () => ({ data: PIXEL.slice(PIXEL.indexOf(",") + 1) }),
    "qr.encode": () => ({ dataUrl: PIXEL }),
    "qr.share": () => ({ completed: true }),
    "browser.available": () => ({ available: params.platform === "android" }),
    "browser.features": () => ({ incognito: true, proxy: true, pageSniffer: true, pageScripts: true, webViewVersion: "143.0.7499.40" }),
    "browser.download": () => null,
    "browser.links": () => ({ links: [] }),
    "browser.configure": () => null,
    "browser.setScripts": () => null,
    "browser.saveFile": ({ id }) => ({ hostId: "local", taskId: `t-${id}` }),
    "browser.discardFile": () => null,
    "browser.entry": () => browserEntry,
    "browser.requestDefault": () => (browserEntry = { ...browserEntry, isDefault: true }),
    "browser.setIcon": ({ on }) => (browserEntry = { ...browserEntry, icon: on }),
    "browser.closeTab": () => null,
    "browser.clearData": () => null,
    "plugins.stage": ({ key }) => {
      stagedPlugins.add(key);
      return null;
    },
    "plugins.staged": ({ key }) => ({ staged: stagedPlugins.has(key) }),
    "plugins.forget": () => {
      stagedPlugins.clear();
      return null;
    },
    "diagnostics.collect": () => ({ device: { model: params.deviceName, os: params.osVersion }, report: "" }),
    "diagnostics.exportLogs": () => ({ completed: true }),
    "diagnostics.sharedLogs": () => ({ state: "needsPermission", folder: "Documents/FluxDown/Logs" }),
    "diagnostics.pickSharedLogs": () => ({ state: "available", folder: "Documents/FluxDown/Logs" }),
    "log.write": () => null,
  };
}
