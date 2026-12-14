/**
 * 按请求 ID 记录各跳的 method、正文标记、请求头及最终响应；下载项按响应线索保守匹配。
 * webRequest 监听接线见 `request-cache.ts`。
 */

const REQUEST_TTL_MS = 60_000;
// DownloadItem has no request ID. Only consider responses immediately before
// the item started (not when its listener happened to run).
const DOWNLOAD_RESPONSE_WINDOW_MS = 250;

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
}

export type CapturedGetRequest = RequestRecord & { method: "GET"; hasBody?: never; bodyObserved: true };

export function isBodylessGet(request: RequestRecord | null | undefined): request is CapturedGetRequest {
  return !!request && request.method === "GET" && request.bodyObserved === true && !request.hasBody;
}

export class RequestRecordCache {
  private readonly byId = new Map<string, RequestRecord>();
  private readonly byDownloadUrl = new Map<string, Set<RequestRecord>>();

  constructor(private readonly finalUrlOnly = false) {}

  private downloadUrl(record: RequestRecord): string {
    return this.finalUrlOnly ? record.url : record.originalUrl;
  }

  getForRequest(url: string, requestId: string): RequestRecord | undefined {
    const record = this.byId.get(requestId);
    return record?.url === url ? record : undefined;
  }

  /** Only a recent matching response identifies a candidate, not just a request sent to the URL. */
  matchDownload(
    item: { url: string; startTime?: string; mime?: string },
    url: string,
    now = Date.now(),
  ): RequestRecord | undefined {
    const records = this.byDownloadUrl.get(this.finalUrlOnly ? url : item.url);
    if (!records || !item.startTime) return undefined;
    const started = Date.parse(item.startTime);
    if (!Number.isFinite(started)) return undefined;
    let matched: RequestRecord | undefined;
    for (const record of records) {
      if (now - record.ts > REQUEST_TTL_MS) continue;
      const response = record.response;
      if (!response) {
        // A request that started on the same URL could have reached this
        // destination via an unobserved redirect or cache revalidation.
        // Only a request known to occur later can be ruled out.
        if (Math.floor(record.requestTime) > started) continue;
        return undefined;
      }
      if (record.url !== url) continue;
      const delay = started - Math.floor(response.time);
      if (delay < 0 || delay > DOWNLOAD_RESPONSE_WINDOW_MS) continue;
      if (item.mime && response.mime && item.mime.toLowerCase() !== response.mime) continue;
      if (matched) return undefined;
      matched = record;
    }
    return matched;
  }

  /** Retire this transaction without evicting another request at the same URL. */
  claim(record: RequestRecord): boolean {
    return this.delete(record);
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

  private delete(record: RequestRecord): boolean {
    if (this.byId.get(record.requestId) !== record) return false;
    this.byId.delete(record.requestId);
    const key = this.downloadUrl(record);
    const records = this.byDownloadUrl.get(key);
    if (records?.delete(record) && records.size === 0) this.byDownloadUrl.delete(key);
    return true;
  }

  clear(): void {
    this.byId.clear();
    this.byDownloadUrl.clear();
  }

  prune(now: number): void {
    for (const record of this.byId.values()) {
      if (now - record.ts > REQUEST_TTL_MS) this.delete(record);
    }
    if (this.byId.size > 1000) {
      // Evict all candidates for a URL together rather than making an
      // ambiguous match look unique just because we ran out of cache space.
      for (const records of this.byDownloadUrl.values()) {
        if (this.byId.size <= 800) break;
        for (const record of records) this.delete(record);
      }
    }
  }

  private set(record: RequestRecord): void {
    const previous = this.byId.get(record.requestId);
    if (previous) this.delete(previous);
    this.byId.set(record.requestId, record);
    const key = this.downloadUrl(record);
    const records = this.byDownloadUrl.get(key);
    if (records) records.add(record);
    else this.byDownloadUrl.set(key, new Set([record]));
  }
}
