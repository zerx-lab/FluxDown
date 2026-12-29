/**
 * 按请求 ID 记录各跳的 method、正文标记、请求头及最终响应；下载项按响应线索保守匹配。
 * webRequest 监听接线见 `request-cache.ts`。
 */

const REQUEST_TTL_MS = 60_000;
// 相隔这么近的同地址响应分不出先后，要靠其他线索区分。它不是匹配上限：「允许下载多个文件」的询问、
// Firefox 的保存位置对话框都会让下载项比响应晚很久才开始。
const DOWNLOAD_RESPONSE_WINDOW_MS = 250;
// 交给 FluxDown 之后，同一文件多久之内再被请求算重复点击；更久的是用户想再下一份。
const REPEAT_CLICK_MS = 1_000;
// 有的 Chromium 分支会自己重发刚被接管的下载。那次请求看不到，只能按下载项开始的时间算，要给服务器的响应留出余量。
const REISSUE_WINDOW_MS = 3_000;

export interface RequestScope {
  tabId: number;
  frameId?: number;
  documentId?: string;
  type?: string;
}

export interface RequestSource extends RequestScope {
  requestId: string;
  type: string;
  method: string;
}

export interface CapturedRequestHeaders {
  source?: RequestSource;
  /** 请求发出时的顶层页面，用于识别 SPA 换页后迟到的响应。 */
  sourcePageUrl?: string;
  cookies: string;
  headers: Record<string, string>;
  ts: number;
  navigationPreload: boolean;
  cookiesHidden?: boolean;
  incomplete?: boolean;
  /** Chromium 不向扩展公开 `<a download>` / 另存为请求的 Cookie、Referer、UA，这里缺了它们。 */
  partial?: true;
  referrer?: string;
}

export interface DownloadResponseMetadata {
  tabId: number;
  contentLength?: number;
  disposition?: { text: string; byteCarrier: boolean };
}

export interface RequestRecord {
  requestId: string;
  url: string;
  originalUrl: string;
  method: string;
  hasBody?: true;
  bodyObserved?: true;
  sentHeaders?: CapturedRequestHeaders;
  pendingRedirect?: true;
  response?: { time: number; mime?: string; metadata?: DownloadResponseMetadata };
  sourcePageUrl?: string;
  requestTime: number;
  ts: number;
  /** 这次响应已交给 FluxDown：等结果期间为 `Infinity`，之后是有结果的时间。 */
  takenOverAt?: number;
}

export type CapturedGetRequest = RequestRecord & { method: "GET"; hasBody?: never; bodyObserved: true };

export function isBodylessGet(request: RequestRecord | null | undefined): request is CapturedGetRequest {
  return !!request && request.method === "GET" && request.bodyObserved === true && !request.hasBody;
}

/** 响应打开的是网页、下载项却是别的类型：这次请求不是下载的来源。 */
function openedAsPage({ response }: RequestRecord, itemMime: string | undefined): boolean {
  const mime = response?.mime;
  return (mime === "text/html" || mime === "application/xhtml+xml") &&
    itemMime !== undefined && itemMime !== mime && !response?.metadata?.disposition;
}

/** 两次请求发出去一模一样：认成哪一次，FluxDown 重新发出的都相同。 */
function sameRequest(a: RequestRecord, b: RequestRecord): boolean {
  const [x, y] = [a.sentHeaders, b.sentHeaders];
  return isBodylessGet(a) && isBodylessGet(b) && x !== undefined && y !== undefined &&
    x.cookies === y.cookies && JSON.stringify(x.headers) === JSON.stringify(y.headers);
}

/** 两次响应给的是同一个文件；长度和文件名都没给时无从判断，按不同文件处理。 */
function sameFile(a: RequestRecord, b: RequestRecord): boolean {
  const [x, y] = [a.response?.metadata, b.response?.metadata];
  return (x?.contentLength !== undefined || x?.disposition !== undefined) &&
    a.response?.mime === b.response?.mime &&
    x.contentLength === y?.contentLength && x.disposition?.text === y?.disposition?.text;
}

/** 有多个候选时按线索缩小；没有一个符合则保持原样。 */
function narrow(records: RequestRecord[], matches: (record: RequestRecord) => boolean): RequestRecord[] {
  if (records.length < 2) return records;
  const kept = records.filter(matches);
  return kept.length > 0 ? kept : records;
}

export class RequestRecordCache {
  private readonly byId = new Map<string, RequestRecord>();

  /** `finalUrlOnly`：Firefox 的下载项只有最终地址。 */
  constructor(private readonly finalUrlOnly = false) {}

  getForRequest(url: string, requestId: string): RequestRecord | undefined {
    const record = this.byId.get(requestId);
    return record?.url === url ? record : undefined;
  }

  /**
   * 找出产生该下载项的请求。下载项不带请求 ID，只能按最终地址和响应时间对应。
   *
   * 首个地址与 MIME 只用来区分多个候选，不作必要条件：页面用 meta / `location.replace` 跳转时
   * Chromium 报告的首个地址是跳转页，http 自动升级为 https 时是升级前的地址；MIME 可能是浏览器
   * 嗅探出来的，与响应头不同。
   */
  matchDownload(
    item: { url: string; startTime?: string; mime?: string },
    url: string,
    now = Date.now(),
  ): RequestRecord | undefined {
    const started = Date.parse(item.startTime ?? "");
    if (!Number.isFinite(started)) return undefined;
    const mime = item.mime?.toLowerCase() || undefined;
    const near: RequestRecord[] = [];
    const earlier: RequestRecord[] = [];
    const unresolved: RequestRecord[] = [];
    for (const record of this.byId.values()) {
      const sameStart = this.finalUrlOnly ? record.url === url : record.originalUrl === item.url;
      if ((!sameStart && record.url !== url) || now - record.ts > REQUEST_TTL_MS) continue;
      if (!record.response) {
        // A request that started on the same URL could have reached this
        // destination via an unobserved redirect or cache revalidation.
        // Only a request known to occur later can be ruled out.
        if (sameStart && Math.floor(record.requestTime) <= started) unresolved.push(record);
        continue;
      }
      const delay = started - Math.floor(record.response.time);
      if (delay < 0 || openedAsPage(record, mime)) continue;
      if (record.takenOverAt === undefined) {
        if (record.url !== url) continue;
      } else if (started - record.takenOverAt > REISSUE_WINDOW_MS) {
        // 已交出的响应只认它的副本和浏览器紧接着的重发，不能认领之后的新下载。
        continue;
      }
      (delay <= DOWNLOAD_RESPONSE_WINDOW_MS ? near : earlier).push(record);
    }
    let candidates = near.length > 0 ? near : earlier;
    if (!this.finalUrlOnly) candidates = narrow(candidates, (record) => record.originalUrl === item.url);
    if (mime) candidates = narrow(candidates, (record) => record.response?.mime === mime);
    // 几次相同的 GET 取最近一次即可；混有带正文的请求时猜错会丢掉表单，留给浏览器。
    if (candidates.length > 1 && !candidates.every(isBodylessGet)) return undefined;
    const match = candidates.sort((a, b) => (b.response?.time ?? 0) - (a.response?.time ?? 0))[0];
    // 还没等到响应的那次也可能是来源。双击产生的两次一模一样，认哪次都行；否则可能配错凭据。
    return match && unresolved.every((record) => sameRequest(record, match)) ? match : undefined;
  }

  /** 双击，或 App 还在启动时反复点击：同一个文件刚交给 FluxDown 又被请求，返回先前那次请求。 */
  repeatedTakeover(request: RequestRecord): RequestRecord | undefined {
    for (const previous of this.byId.values()) {
      if (previous.takenOverAt !== undefined && request.requestTime - previous.takenOverAt <= REPEAT_CLICK_MS &&
          (previous.url === request.url || previous.originalUrl === request.originalUrl) &&
          sameFile(previous, request)) return previous;
    }
    return undefined;
  }

  /** Retire this transaction without evicting another request at the same URL. */
  claim(record: RequestRecord): boolean {
    return this.byId.get(record.requestId) === record && this.byId.delete(record.requestId);
  }

  record(
    requestId: string,
    url: string,
    method: string,
    hasBody: true | undefined,
    now: number,
    requestTime = now,
    sourcePageUrl?: string,
  ): void {
    const previous = this.getForRequest(url, requestId);
    if (previous?.pendingRedirect && previous.method === method) {
      // Browsers can omit requestBody on the next hop of a 307/308.
      hasBody ??= previous.hasBody;
    }
    this.set({
      requestId, url, originalUrl: previous?.originalUrl ?? url, method, hasBody, bodyObserved: true,
      requestTime: previous?.requestTime ?? requestTime, sourcePageUrl: previous ? previous.sourcePageUrl : sourcePageUrl, ts: now,
    });
  }

  recordHeaders(
    requestId: string,
    url: string,
    method: string,
    sentHeaders: CapturedRequestHeaders | undefined,
    requestTime = sentHeaders?.ts ?? Date.now(),
  ): void {
    const previous = this.getForRequest(url, requestId);
    const hasBody = previous?.method === method ? previous.hasBody : undefined;
    this.set({
      requestId, url, originalUrl: previous?.originalUrl ?? url, method, hasBody, bodyObserved: previous?.method === method ? previous.bodyObserved : undefined, sentHeaders,
      requestTime: previous?.requestTime ?? requestTime, sourcePageUrl: previous?.sourcePageUrl, ts: sentHeaders?.ts ?? Date.now(),
    });
  }

  recordResponse(
    requestId: string,
    url: string,
    method: string,
    time: number,
    mime: string | undefined,
    now: number,
    metadata?: DownloadResponseMetadata,
  ): void {
    const record = this.getForRequest(url, requestId);
    if (!record || record.method !== method || record.pendingRedirect || record.response) return;
    record.response = { time, mime, metadata };
    record.ts = now;
  }

  redirect(
    requestId: string,
    fromUrl: string,
    toUrl: string,
    method: string,
    statusCode: number,
    now: number,
  ): void {
    const previous = this.getForRequest(fromUrl, requestId);
    if (!previous) return;
    // Do not propagate a body across a redirect that can change the method.
    const hasBody = (statusCode === 307 || statusCode === 308) && previous.method === method
      ? previous.hasBody : undefined;
    this.set({
      requestId, url: toUrl, originalUrl: previous.originalUrl, method, hasBody,
      pendingRedirect: true, requestTime: previous.requestTime, sourcePageUrl: previous.sourcePageUrl, ts: now,
    });
  }

  /** 没等到响应就失败的请求（连点链接时被后一次导航取消等）不是任何下载的来源，不再参与匹配。 */
  fail(requestId: string): void {
    if (this.byId.get(requestId)?.response === undefined) this.byId.delete(requestId);
  }

  clear(): void {
    this.byId.clear();
  }

  prune(now: number): void {
    for (const [id, record] of this.byId) {
      if (now - record.ts > REQUEST_TTL_MS) this.byId.delete(id);
    }
    if (this.byId.size > 1000) {
      for (const id of this.byId.keys()) {
        if (this.byId.size <= 800) break;
        this.byId.delete(id);
      }
    }
  }

  /** 重新插入以保持「最近更新在后」，容量淘汰从最旧的开始。 */
  private set(record: RequestRecord): void {
    this.byId.delete(record.requestId);
    this.byId.set(record.requestId, record);
  }
}
