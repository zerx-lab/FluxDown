// 外壳桥接的数据形状。字段与 `app/CONTRACT.md` §3 一一对应；改这里先改契约。
import type {
  AgentEvent,
  AgentSnapshot,
  ErrorReason,
  PendingCaptureDto,
  QueuePositionDto,
  ServiceHello,
  TaskDto,
  UpdateStatusDto,
} from "../shared/protocol";

// —— 3.1 启动参数 ——

export type PrefValue = string | number | boolean;
export type PrefValues = Record<string, PrefValue>;

export interface LaunchParams {
  platform: "android" | "ios";
  /** `"16"` / `"27.2"`。 */
  osVersion: string;
  /** 仅 Android。 */
  apiLevel: number | null;
  appVersion: string;
  /** `store` = iOS 商店版：不出现 BT、eD2K、插件与组件的任何入口。 */
  flavor: "full" | "store";
  /** `capture` = Android 外部下载确认窗。 */
  surface: "main" | "capture";
  deviceName: string;
  /** 本设备偏好全量。 */
  prefs: PrefValues;
  /** 应用内选定的语言；`null` = 跟随系统。 */
  locale: string | null;
  systemLocales: string[];
  /** 仅 iOS：外壳注册了哪些系统控件（CONTRACT §3.12），没有列出的由界面自绘。 */
  controls?: string[];
}

// —— 3.2 会话 ——

/** 内嵌引擎的主机 id。 */
export const LOCAL_HOST_ID = "local";

/** 外壳给出的失败：`message` 只进日志，`text` 是能直接显示的本地化句子（CONTRACT §3）。 */
export interface ShellFailure {
  code: string;
  message: string;
  text?: string;
  /** 主机给出的失败才有，字段见 `RpcErrorData`。 */
  data?: unknown;
}

/** Rust 核心给出的失败；`code` 是协议错误码。 */
export interface WireError {
  code: string;
  message: string;
  reason?: ErrorReason | null;
  retryable?: boolean;
}

export interface ImportRetry {
  /** 即将进行的第几次重发（1 起）。 */
  attempt: number;
  max: number;
  delaySecs: number;
}

export interface ImportProgress {
  total: number;
  /** 已有结论（成功或失败）的条目数。 */
  done: number;
  failed: number;
  retry: ImportRetry | null;
}

export interface ImportSummary {
  total: number;
  succeeded: number;
  failed: number;
  /** 取消或断线后没有提交、或结果无法确认的条目数。 */
  notSubmitted: number;
  cancelled: boolean;
  firstError: WireError | null;
  /** 失败与未提交条目的序号（各组 `items` 按给定顺序拼接后的位置）。 */
  unfinished: number[];
}

export type ImportUpdate =
  | { kind: "progress"; progress: ImportProgress }
  | { kind: "finished"; summary: ImportSummary };

/** `wire` 事件里一批的元素（`native/mobile/src/wire.rs`）。 */
export type WireItem =
  | { t: "snapshot"; hello: ServiceHello; snapshot: AgentSnapshot }
  /** 上一份快照的表的下一段；收满 `taskTotal` / `queueTotal` 即完整，之后才有事件。 */
  | { t: "page"; tasks: TaskDto[]; queuePositions: QueuePositionDto[] }
  | { t: "event"; event: AgentEvent }
  | { t: "stale" }
  | { t: "import"; importId: string; update: ImportUpdate }
  | { t: "fatal"; error: WireError };

/** 只能更新主机的连接：主机协议与应用不同、`session.open` 被拒时使用。 */
export interface HostUpdateLink {
  linkId: string;
  hostVersion: string;
  /** 主机比应用新：该更新的是应用。 */
  hostIsNewer: boolean;
}

// —— 3.3 主机名册 ——

export interface SavedHost {
  id: string;
  name: string;
  endpoint: string;
  linkFingerprint: string | null;
}

/** `hosts` 不含本机。 */
export interface HostRoster {
  hosts: SavedHost[];
  currentId: string;
}

// —— 3.5 文件与目录 ——

export interface DirectoryListing {
  path: string;
  parent: string | null;
  entries: { name: string; path: string }[];
  access: "ok" | "needsAccess" | "protected";
}

export interface DirectoryCheck {
  writable: boolean;
  needsAccess: boolean;
  removable: boolean;
  freeBytes: number | null;
}

export interface StorageVolume {
  label: string;
  path: string;
  removable: boolean;
  freeBytes: number;
  totalBytes: number;
}

export interface StorageInfo {
  defaultDir: string;
  publicDir: string | null;
  volumes: StorageVolume[];
}

export interface TorrentToken {
  token: string;
  name: string;
  size: number;
}

export interface TorrentSubmission {
  sessionId: string;
  tokens: string[];
  saveDir: string;
  queueId: string;
  startPaused: boolean;
}

export interface TorrentSubmitResult {
  created: string[];
  failed: ({ name: string } & ShellFailure)[];
}

export interface ExportItem {
  taskId: string;
  /** 任务记录被清理后仍要显示的文件名。 */
  name: string;
  state: "waiting" | "copying" | "done" | "failed";
  copied: number;
  total: number;
  /** 失败的原文，只进日志。 */
  message?: string;
  /** 失败的原因，可以直接显示。 */
  text?: string;
  /** 用户选了「移动」，但原文件保留：网盘等无法确认已存妥，或仍在做种。不是出错。 */
  sourceKept?: boolean;
}

// —— 3.6 权限与系统设置 ——

export type PermissionName = "notifications" | "allFiles" | "localNetwork" | "batteryUnrestricted";
export type PermissionState = "granted" | "denied" | "undetermined" | "unsupported";
export type SystemSettingsPage = "app" | "notifications" | "promoted" | "defaultLinks" | "battery";

export interface BackgroundStatus {
  continuedProcessing: boolean;
  promoted: "on" | "off" | "unsupported";
  restricted: boolean;
}

// —— 3.7 唤起 ——

export interface CaptureLink {
  url: string;
  fileName: string | null;
  /** 来源已经知道的字节数。 */
  size: number | null;
  /** 声音在另一个文件里：两个一起下载，合成一个。只有内置浏览器会给。 */
  audioUrl?: string | null;
}

/** `browser.download` 的一项；音轨由外壳按 `url` 补上。 */
export interface BrowserDownloadItem extends Omit<CaptureLink, "audioUrl"> {
  /** 缺省时由外壳按所在网页给出。 */
  referer?: string;
  headers?: Record<string, string>;
}

/** 一次唤起。外壳收到它的 `capture.done` 才发下一个；多条链接共用同一份 Cookie 与请求头。 */
export interface CaptureRequest {
  id: string;
  source: "url" | "share" | "tile" | "shortcut" | "notification" | "browser";
  links: CaptureLink[];
  text: string | null;
  saveDir: string | null;
  saveDirState: "none" | "ready" | "confirm" | "unwritable";
  userAgent: string | null;
  referer: string | null;
  cookies: string | null;
  headers: Record<string, string>;
  hlsHint: boolean;
  /** 要用 POST 提交的 urlencoded 请求体；没有时是普通的 GET。只有内置浏览器会给。 */
  form?: string | null;
  /** 只有网页里才有的文件，内容由外壳取：`links` 为空，用 `browser.saveFile` 或 `browser.discardFile` 答复 `id`。 */
  file?: { name: string; size: number; /** 会存进应用目录，用户还没有选过保存位置。 */ inAppFolder: boolean } | null;
  torrentTokens: TorrentToken[];
  /** 扩展名规则命中的设备：`cloud:<deviceId>` 或 `link:<指纹>`，供「下载到」预选。 */
  suggestedTarget: string | null;
  /** 没能按规则下发的原因；取值就是词条键。 */
  routingError: NonNullable<PendingCaptureDto["routingError"]> | null;
  /** 免打扰建任务失败、退回确认时的原因。 */
  failure: ShellFailure | null;
}

/** `uncertain`：请求已经发出、没有等到答复，用户先关了窗口。只有独立的外部确认窗会发，由外壳提示。 */
export type CaptureResult = "created" | "dismissed" | "failed" | "uncertain";

/** 免打扰的结果。`target` 与 `suggestedTarget` 同形，只有下发到设备时才有。 */
export interface CaptureSettled {
  result: "created" | "sent" | "uncertain";
  hostId: string;
  taskId: string | null;
  target: string | null;
}

export interface SharedLogs {
  state: "needsPermission" | "available" | "unavailable";
  folder: string;
}

export type OpenTarget =
  | { target: "task"; hostId: string; taskId: string }
  | { target: "downloads"; hostId: string }
  | { target: "selection"; hostId: string; requestId: string }
  | { target: "export"; hostId: string }
  | { target: "update" }
  /** 从桌面图标或其他应用的链接进入内置浏览器；`url` 为 null 时回到上次的标签页。仅 Android。 */
  | { target: "browser"; url: string | null };

// —— 3.8 通知 ——

export interface CompletedNotice {
  hostId: string;
  taskId: string;
  fileName: string;
}

// —— 3.9 应用更新（`native/mobile/src/update.rs`）——

/** 与协议的 `UpdateStatusDto` 同形；应用自己的更新没有安装形态。 */
export type AppUpdateStatus = Omit<UpdateStatusDto, "installKind"> & {
  /** 安装程序的界面已关闭，应用没有被替换；安装可能仍在后台进行。 */
  installerClosed: boolean;
};

export interface UpdateInstallResult {
  result: "handedOff" | "needsConfirm" | "rejected";
  activeDownloads?: number;
  reason?: string;
}

// —— 3.10 局域网、图片、诊断 ——

export interface LanDevice {
  name: string;
  address: string;
  fingerprint: string | null;
}

export interface PickedImage {
  token: string;
  dataUrl: string;
  width: number;
  height: number;
}

// —— 3.11 内置浏览器（Android）——

export interface BrowserFeatures {
  /** 能开无痕标签页。 */
  incognito: boolean;
  /** 网页与下载走同一个代理；没有指定代理时也为 `true`。 */
  proxy: boolean;
  /** 能在网页里识别视频；否则只从网络请求里找。 */
  pageSniffer: boolean;
  /** 能在隔离环境里运行插件的页面脚本。 */
  pageScripts: boolean;
  webViewVersion: string;
}

export interface BrowserPageLink {
  url: string;
  /** 链接文字，或图片的说明。 */
  text: string;
  /** 小写的元素名，如 `a`、`img`。 */
  tag: string;
}

/** 用户已同意的一条插件页面脚本。 */
export interface BrowserScript {
  identity: string;
  id: string;
  version: string;
  matches: string[];
  excludeMatches: string[];
  runAt: "document_start" | "document_end" | "document_idle";
  world: "isolated" | "main";
  allFrames: boolean;
  code: string;
}

/** 内置浏览器在系统里的入口。 */
export interface BrowserEntry {
  /** 是系统的默认浏览器。 */
  isDefault: boolean;
  /** 桌面上有单独的浏览器图标。 */
  icon: boolean;
}

// —— 调用表与事件表 ——

interface Call<Args, Result> {
  args: Args;
  result: Result;
}

/** 外壳实现的全部调用：参数与返回。没有参数的调用 `args` 为 `void`。 */
export interface HostCalls {
  "session.open": Call<{ hostId: string }, { sessionId: string }>;
  "session.close": Call<{ sessionId: string }, null>;
  "session.retry": Call<{ sessionId: string }, null>;
  /** 返回协议结果的 JSON 文本，由 `native.core.invoke` 解析。 */
  "core.invoke": Call<{ sessionId: string; method: string; params?: object }, string>;

  "hostUpdate.open": Call<{ hostId: string }, HostUpdateLink>;
  "hostUpdate.check": Call<{ linkId: string; channel?: string }, UpdateStatusDto>;
  "hostUpdate.install": Call<{ linkId: string }, UpdateStatusDto>;
  "hostUpdate.cancel": Call<{ linkId: string }, UpdateStatusDto>;
  "hostUpdate.close": Call<{ linkId: string }, null>;

  "hosts.list": Call<void, HostRoster>;
  /** 先真实连接再保存。`verify: false` 直接保存，只用于连接已报 `protocolIncompatible`、要存下来再更新主机。 */
  "hosts.add": Call<
    { name: string; endpoint: string; accessKey: string; linkFingerprint?: string; verify?: boolean },
    { host: SavedHost }
  >;
  /** `verify`：先用新值（缺的用已存的）真实连接，失败则名册不变。省略时主机关机也能改。 */
  "hosts.update": Call<{ id: string; name?: string; endpoint?: string; accessKey?: string; verify?: boolean }, { host: SavedHost }>;
  "hosts.remove": Call<{ id: string }, null>;
  "hosts.setCurrent": Call<{ id: string }, null>;

  "prefs.set": Call<{ values: Record<string, PrefValue | null> }, null>;
  "secure.authenticate": Call<{ reason: string }, { ok: boolean }>;
  "locale.set": Call<{ tag: string | null }, null>;

  "files.open": Call<{ path: string }, null>;
  "files.openFolder": Call<{ path: string }, null>;
  /** 任何一个文件不能分享就整体拒绝，消息里写明文件名。 */
  "files.share": Call<{ paths: string[] } | { text: string }, { completed: boolean }>;
  "files.canOpen": Call<{ path: string }, { file: boolean; folder: boolean }>;
  /** 只有 iOS 有；Android 用 `files.listDirectories` 逐级浏览。 */
  "files.pickDirectory": Call<{ initial?: string }, { path: string }>;
  "files.listDirectories": Call<{ path: string }, DirectoryListing>;
  "files.createDirectory": Call<{ parent: string; name: string }, { path: string }>;
  "files.checkDirectory": Call<{ path: string }, DirectoryCheck>;
  "files.storage": Call<void, StorageInfo>;
  "files.pickTorrents": Call<void, { files: TorrentToken[] }>;
  "files.submitTorrents": Call<TorrentSubmission, TorrentSubmitResult>;
  "files.readText": Call<{ mimeTypes: string[] }, { name: string; text: string }>;
  "files.exportText": Call<{ name: string; mime: string; text: string }, { completed: boolean }>;
  "export.pickTree": Call<void, { uri: string; label: string }>;
  "export.clearTree": Call<void, null>;
  "export.retry": Call<{ taskId: string }, null>;

  "permission.status": Call<{ name: PermissionName }, { state: PermissionState }>;
  "permission.request": Call<{ name: PermissionName }, { state: PermissionState }>;
  "system.openSettings": Call<{ page: SystemSettingsPage }, null>;
  "system.openUrl": Call<{ url: string }, null>;
  /** 仅 Android：退到后台，回到打开这里的那个应用。 */
  "system.leave": Call<void, null>;
  "system.keepAwake": Call<{ on: boolean }, null>;
  "system.background": Call<void, BackgroundStatus>;
  "tile.request": Call<void, { result: "added" | "alreadyAdded" | "dismissed" | "unsupported" }>;
  "clipboard.read": Call<void, { text: string | null }>;
  "clipboard.write": Call<{ text: string; sensitive?: boolean }, null>;

  "app.ready": Call<void, null>;
  "capture.done": Call<{ id: string; result: CaptureResult }, null>;
  "notify.test": Call<void, { delivered: boolean }>;

  "update.status": Call<void, AppUpdateStatus>;
  "update.check": Call<void, AppUpdateStatus>;
  "update.download": Call<void, AppUpdateStatus>;
  "update.cancel": Call<void, AppUpdateStatus>;
  /** `chooser`：由系统选择器挑安装程序。 */
  "update.install": Call<{ confirmed?: boolean; chooser?: boolean }, UpdateInstallResult>;
  "update.setChannel": Call<{ channel: string }, AppUpdateStatus>;
  "update.skip": Call<{ version: string }, null>;

  "lan.browse.start": Call<void, null>;
  "lan.browse.stop": Call<void, null>;
  "image.pickAvatar": Call<void, PickedImage>;
  "image.avatarData": Call<{ token: string }, { data: string }>;
  "qr.encode": Call<{ text: string }, { dataUrl: string }>;
  /** 把二维码画成白底 PNG，用系统分享面板发出。`name` 不带扩展名。 */
  "qr.share": Call<{ text: string; name: string }, { completed: boolean }>;
  /** 只看有没有系统 WebView，不加载它。 */
  "browser.available": Call<void, { available: boolean }>;
  /** 会加载 WebView，用到浏览器时才调。 */
  "browser.features": Call<void, BrowserFeatures>;
  /**
   * 下载用户在这个标签页里选中的地址，与网页自己触发的下载同一条路：补齐 Cookie、来源页与 UA，
   * 免打扰时直接建任务，否则在标签页的组件上发 `download`。`fileName` 为 null 时由外壳识别。
   */
  "browser.download": Call<{ tabId: string; items: BrowserDownloadItem[] }, null>;
  /** 本页（含内嵌框架）里的链接。 */
  "browser.links": Call<{ tabId: string }, { links: BrowserPageLink[] }>;
  /** 嗅探脚本的配置，JSON 文本；之后打开的网页生效。 */
  "browser.configure": Call<{ sniffer: string }, null>;
  /** 整体替换插件页面脚本；之后打开的网页生效。 */
  "browser.setScripts": Call<{ scripts: BrowserScript[] }, null>;
  /** 保存 `CaptureRequest.file`，任务总在本机主机上。失败后可以再试。 */
  "browser.saveFile": Call<{ id: string }, { hostId: string; taskId: string }>;
  "browser.discardFile": Call<{ id: string }, null>;
  "browser.entry": Call<void, BrowserEntry>;
  /** 请用户设为默认浏览器，用户处理完才返回。 */
  "browser.requestDefault": Call<void, BrowserEntry>;
  "browser.setIcon": Call<{ on: boolean }, BrowserEntry>;
  /** 标签页已关闭：释放网页，不留状态。 */
  "browser.closeTab": Call<{ tabId: string }, null>;
  "browser.clearData": Call<{ cookies: boolean; storage: boolean; cache: boolean }, null>;
  /** 把插件包写进应用缓存目录，同一 `key` 整个替换。`base: "gpui"`：旧桌面脚本，兼容层运行时由外壳接在入口之后。 */
  "plugins.stage": Call<{ key: string; entry: string; base?: "gpui"; files: StagedFile[] }, null>;
  "plugins.staged": Call<{ key: string }, { staged: boolean }>;
  /** 删除这些数据归属（`<hostId>/<identity>`）的界面存储与已落盘的包。 */
  "plugins.forget": Call<{ scopes: string[] }, null>;
  "diagnostics.collect": Call<void, { device: Record<string, string>; report: string }>;
  /** `null` = 本机：引擎打不开时没有会话，外壳直接读磁盘上的日志。 */
  "diagnostics.exportLogs": Call<{ sessionId: string | null }, { completed: boolean }>;
  /** 仅 Android：脱敏日志持续写进共享目录，应用打不开时用户也能取到。 */
  "diagnostics.sharedLogs": Call<void, SharedLogs>;
  /** 用系统目录选择器授权 `folder`；选了别的目录以 `invalidArgument` 拒绝。 */
  "diagnostics.pickSharedLogs": Call<void, SharedLogs>;
  "log.write": Call<{ level: "warn" | "error"; message: string }, null>;
}

/** 插件包里的一个文件；`path` 相对包根，用 `/` 分隔。 */
export interface StagedFile {
  path: string;
  encoding: "utf8" | "base64";
  data: string;
}

export type HostCallName = keyof HostCalls;

/** 外壳发来的全部事件。 */
export interface HostEventMap {
  wire: { sessionId: string; batch: string };
  "wire.end": { sessionId: string };
  "hostUpdate.status": { linkId: string; status: UpdateStatusDto };
  "hostUpdate.closed": { linkId: string };
  "hosts.changed": HostRoster;
  "prefs.changed": { values: PrefValues };
  "export.changed": { items: ExportItem[] };
  capture: CaptureRequest;
  "capture.settled": CaptureSettled;
  open: OpenTarget;
  lifecycle: { visible: boolean };
  "notify.completed": CompletedNotice;
  "update.changed": AppUpdateStatus;
  "lan.found": { devices: LanDevice[]; error: string | null };
  /** 网页组件已经卸下时才到的下载；`tabId` 的标签页可能已经关闭。 */
  "browser.captured": { tabId: string; request: CaptureRequest };
  /** 同组件的 `close`，网页组件不在时用它。 */
  "browser.closed": { tabId: string; blank: boolean };
}

export type HostEventName = keyof HostEventMap;
