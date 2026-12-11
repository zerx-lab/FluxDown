/**
 * 浏览器下载的来源判定（纯模块，零浏览器依赖，可在 bun 下测试）。
 *
 * FluxDown 引擎只能拿 URL 重新向服务器请求。字节只存在于浏览器内部的下载必须留给浏览器：
 * - 本地 scheme：`blob:` / `data:` / `filesystem:` / `chrome-extension:` 等（页面内存、
 *   沙箱文件系统或扩展包内资源，外部进程无从读取）；
 * - Service Worker 合成：流式保存、网盘 / 网页 IM 的流式下载，地址是普通 http(s)，
 *   但响应由页面 SW 在浏览器内拼出，服务器上并不存在，按 URL 重放只会拿到 404 / 网页。
 *
 * SW 合成没有直接标记，按两条证据联合判定，只在 SW 作用域内收紧，避免误伤普通下载：
 * 1. 下载地址落在页面上报的 SW 作用域内；
 * 2. 没有真实发往网络的请求（Chrome 下 SW 自行响应的导航不触发 webRequest；SW 直通
 *    `fetch(event.request)` 会触发），或该响应被明确判为合成（Firefox：无服务器 IP 且非缓存）。
 * 误判方向只会是「交给浏览器下载」，不会把不可重放的地址交给引擎。
 */

const REPLAYABLE_PROTOCOLS: Record<string, true> = { "http:": true, "https:": true, "ftp:": true };

/** 引擎能独立按 URL 重放的地址（http / https / ftp）。 */
export function isReplayableUrl(url: string): boolean {
  try {
    return REPLAYABLE_PROTOCOLS[new URL(url).protocol] === true;
  } catch {
    return false;
  }
}

/** 仅在浏览器内存中产出字节、需通过浏览器代管归档的本地 scheme（`blob:` / `data:`）。 */
export function isBrowserOnlyScheme(url: string): boolean {
  const lower = url.trim().toLowerCase();
  return lower.startsWith("blob:") || lower.startsWith("data:");
}

/**
 * 浏览器代管下载是否已确认落盘（可以安全通知桌面端建任务并弹进度窗）。
 *
 * - Chrome 开启「下载前询问保存位置」时，`onDeterminingFilename` 放行后下载项处于
 *   `state: "in_progress"`、`filename: ""`、`bytesReceived: 0`；此时用户仍在系统
 *   Save As 对话框里尚未确认，返回 false，避免 FD 抢焦点弹窗或用户取消后残留任务。
 * - Chrome 未开启询问位置、用户在 Save As 点了保存、或 Firefox（用户确认后才触发
 *   `onCreated`）时，`filename` 非空 / 已有写入字节 / 已完成，返回 true。
 */
export function isBrowserDownloadReadyToStart(item: {
  state?: string;
  filename?: string;
  bytesReceived?: number;
}): boolean {
  if (item.state === "complete") return true;
  if (item.state === "interrupted") return false;
  // Chrome 在 Save As 对话框打开期间后台会提前缓冲下载流（对 blob: 往往瞬间
  // bytesReceived == totalBytes），但用户点「保存」前 filename 严格为空串。
  // 因此绝不能以 bytesReceived > 0 判定就绪，只认非空 filename（或已 complete）。
  return typeof item.filename === "string" && item.filename.trim().length > 0;
}

/** 从浏览器返回的本机完整路径（支持 `/` 与 Windows `\`）提取文件名。 */
export function basenameFromBrowserPath(fullPath: string): string {
  const trimmed = fullPath.trim();
  if (!trimmed) return "";
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] ?? "";
}

/** 已结束这么久的下载记录算历史：新下载的 onCreated 紧跟开始 / 结束时刻，留足调度抖动。 */
const HISTORY_ITEM_AGE_MS = 60_000;

/**
 * `downloads.onCreated` 送来的是否只是历史记录。
 *
 * Chromium 载入下载历史时会为每条旧记录补发一次 onCreated（状态已是 complete / interrupted）；
 * 上千条历史逐条走拦截判定会拖慢浏览器启动（#1357），已完成的 blob: 记录还会被当成新下载代管。
 * 新下载创建时是 in_progress；瞬间完成或响应前就失败的新下载可能直接以终态创建，但结束
 * （无结束时刻则取开始）时刻就在刚才。时刻缺失或无法解析时按新下载处理。
 */
export function isDownloadHistoryItem(
  item: { state?: string; startTime?: string; endTime?: string },
  now: number,
): boolean {
  if (item.state !== "complete" && item.state !== "interrupted") return false;
  const settledAt = Date.parse(item.endTime || item.startTime || "");
  return Number.isFinite(settledAt) && now - settledAt > HISTORY_ITEM_AGE_MS;
}

/**
 * 浏览器下载项是否应跳过代管（已中断、历史旧记录、或已完成但磁盘文件已不存在）。
 * 已移动或删除的已完成记录绝不应在桌面端建任务或弹进度窗。
 */
export function isSkippedBrowserHandoffItem(
  item: { state?: string; startTime?: string; endTime?: string; exists?: boolean },
  now: number,
): boolean {
  if (item.state === "interrupted") return true;
  if (isDownloadHistoryItem(item, now)) return true;
  if (item.state === "complete" && item.exists === false) return true;
  return false;
}

/** 镜像引擎 `native/engine/src/downloader.rs` 的 `BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE`。 */
export const BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE =
  "The downloaded file was moved or deleted before archiving";

/**
 * 归档失败后是否应弹「已回退到浏览器下载」通知。
 * 仅当源文件仍留在浏览器下载目录时才提示回退；文件已缺失时桌面端已标失败并给出失败提示，
 * 再弹「已回退到浏览器下载」会与事实矛盾。
 */
export function shouldNotifyFallbackOnArchiveFailure(
  failureMessage: string | undefined,
  browserItemExists: boolean | undefined,
): boolean {
  if (failureMessage?.trim() === BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE) return false;
  if (browserItemExists === false) return false;
  return true;
}

/** 规范化 SW 作用域：仅接受 http(s)，去掉 query / hash。非法返回 null。 */
export function normalizeScope(scope: string): string | null {
  let parsed: URL;
  try {
    parsed = new URL(scope);
  } catch {
    return null;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
  return `${parsed.origin}${parsed.pathname}`;
}

/**
 * 作用域是否属于上报它的帧：SW 只能注册在同源路径下，跨源上报一律拒绝，
 * 防止页面借此让其它站点的下载失去接管。
 */
export function scopeBelongsTo(scope: string, frameUrl: string): boolean {
  const normalized = normalizeScope(scope);
  if (!normalized) return false;
  try {
    return new URL(normalized).origin === new URL(frameUrl).origin;
  } catch {
    return false;
  }
}

/** 已知的 Service Worker 作用域（前缀匹配，插入序淘汰）。 */
export class ServiceWorkerScopes {
  private readonly scopes = new Set<string>();

  constructor(private readonly capacity = 256) {}

  /** 恢复持久化的列表；非字符串 / 非法项跳过。 */
  static from(stored: unknown, capacity?: number): ServiceWorkerScopes {
    const registry = new ServiceWorkerScopes(capacity);
    if (Array.isArray(stored)) {
      for (const item of stored) if (typeof item === "string") registry.add(item);
    }
    return registry;
  }

  /** 记录作用域；返回是否新增（调用方据此决定是否持久化）。 */
  add(scope: string): boolean {
    const normalized = normalizeScope(scope);
    if (!normalized || this.scopes.has(normalized)) return false;
    if (this.scopes.size >= this.capacity) {
      const oldest = this.scopes.values().next().value;
      if (oldest !== undefined) this.scopes.delete(oldest);
    }
    this.scopes.add(normalized);
    return true;
  }

  /** `url` 是否落在任一作用域内。 */
  covers(url: string): boolean {
    if (this.scopes.size === 0) return false;
    for (const scope of this.scopes) {
      if (url.startsWith(scope)) return true;
    }
    return false;
  }

  toJSON(): string[] {
    return [...this.scopes];
  }
}

/**
 * 某个 URL 的网络证据：
 * - `network`：浏览器确实把请求发往了网络（SW 直通也算）；
 * - `synthetic`：响应被明确判为浏览器内合成；
 * - `none`：没有观察到任何网络请求。
 */
export type NetworkEvidence = "network" | "synthetic" | "none";

/** 只能由浏览器完成的下载原因；`null` = 可交给引擎。 */
export type BrowserOnlyReason = "local-scheme" | "service-worker";

/**
 * 判定下载是否只能由浏览器完成。`urls` 为下载项的原始地址与重定向后的地址（可含空串）。
 */
export function browserOnlyReason(
  urls: readonly (string | undefined)[],
  scopes: ServiceWorkerScopes,
  evidenceOf: (url: string) => NetworkEvidence,
): BrowserOnlyReason | null {
  const list = urls.filter((u): u is string => typeof u === "string" && u.length > 0);
  if (list.length === 0 || list.some((u) => !isReplayableUrl(u))) return "local-scheme";
  if (!list.some((u) => scopes.covers(u))) return null;
  let network = false;
  for (const u of list) {
    const evidence = evidenceOf(u);
    if (evidence === "synthetic") return "service-worker";
    if (evidence === "network") network = true;
  }
  return network ? null : "service-worker";
}
