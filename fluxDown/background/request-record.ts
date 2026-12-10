/**
 * 按请求 ID 记录各跳的 method、正文是否存在、实际发送的请求头；下载项按最终 URL 保守匹配。
 * webRequest 监听接线见 `request-cache.ts`。
 */

const REQUEST_TTL_MS = 60_000;

export interface CapturedRequestHeaders {
  cookies: string;
  headers: Record<string, string>;
  ts: number;
  navigationPreload: boolean;
}

export interface RequestRecord {
  requestId: string;
  url: string;
  method: string;
  hasBody?: true;
  sentHeaders?: CapturedRequestHeaders;
  pendingRedirect?: true;
  ts: number;
}

export type CapturedGetRequest = RequestRecord & { method: "GET"; hasBody?: never };

export function isBodylessGet(request: RequestRecord | null | undefined): request is CapturedGetRequest {
  return !!request && request.method === "GET" && !request.hasBody;
}

export class RequestRecordCache {
  private readonly byId = new Map<string, RequestRecord>();
  private readonly byUrl = new Map<string, Set<RequestRecord>>();

  getForRequest(url: string, requestId: string): RequestRecord | undefined {
    const record = this.byId.get(requestId);
    return record?.url === url ? record : undefined;
  }

  /** The downloads API has no request ID. Never guess between competing requests. */
  getForDownload(url: string, now = Date.now()): RequestRecord | null | undefined {
    const records = this.byUrl.get(url);
    if (!records) return undefined;
    if (records.size > 1) return null;
    const record = records.values().next().value;
    return record && now - record.ts <= REQUEST_TTL_MS ? record : undefined;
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
  ): void {
    const previous = this.getForRequest(url, requestId);
    if (previous?.pendingRedirect && previous.method === method) {
      // Browsers can omit requestBody on the next hop of a 307/308.
      hasBody ??= previous.hasBody;
    }
    this.set({ requestId, url, method, hasBody, ts: now });
  }

  recordHeaders(requestId: string, url: string, method: string, sentHeaders: CapturedRequestHeaders): void {
    const previous = this.getForRequest(url, requestId);
    const hasBody = previous?.method === method ? previous.hasBody : undefined;
    this.set({ requestId, url, method, hasBody, sentHeaders, ts: sentHeaders.ts });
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
    if (statusCode !== 307 && statusCode !== 308) {
      // Do not attach a POST to a redirect whose follow-up will be a GET.
      if (previous) this.delete(previous);
      return;
    }
    if (!previous && (method === "GET" || method === "HEAD")) return;
    const hasBody = previous?.method === method ? previous.hasBody : undefined;
    this.set({ requestId, url: toUrl, method, hasBody, pendingRedirect: true, ts: now });
  }

  private delete(record: RequestRecord): boolean {
    if (this.byId.get(record.requestId) !== record) return false;
    this.byId.delete(record.requestId);
    const records = this.byUrl.get(record.url);
    if (records?.delete(record) && records.size === 0) this.byUrl.delete(record.url);
    return true;
  }

  clear(): void {
    this.byId.clear();
    this.byUrl.clear();
  }

  prune(now: number): void {
    for (const record of this.byId.values()) {
      if (now - record.ts > REQUEST_TTL_MS) this.delete(record);
    }
    if (this.byId.size > 1000) {
      // Evict all candidates for a URL together rather than making an
      // ambiguous match look unique just because we ran out of cache space.
      for (const records of this.byUrl.values()) {
        if (this.byId.size <= 800) break;
        for (const record of records) this.delete(record);
      }
    }
  }

  private set(record: RequestRecord): void {
    const previous = this.byId.get(record.requestId);
    if (previous) this.delete(previous);
    this.byId.set(record.requestId, record);
    const records = this.byUrl.get(record.url);
    if (records) records.add(record);
    else this.byUrl.set(record.url, new Set([record]));
  }
}
