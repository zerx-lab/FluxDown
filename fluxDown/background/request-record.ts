/**
 * 导航请求事务（method + body）按请求 ID 跨跳转保存，按最终 URL 匹配下载项。
 * webRequest 监听接线见 `request-cache.ts`。
 */

export type CapturedBody =
  | { kind: "formData"; fields: Record<string, string[]> }
  | { kind: "raw"; bytesB64: string; contentType?: string };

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
  /** null: the body cannot be reconstructed. */
  body?: CapturedBody | null;
  sentHeaders?: CapturedRequestHeaders;
  pendingRedirect?: true;
  ts: number;
}

export class RequestRecordCache {
  private readonly byId = new Map<string, RequestRecord>();
  private readonly byUrl = new Map<string, Set<RequestRecord>>();

  getForRequest(url: string, requestId: string): RequestRecord | undefined {
    const record = this.byId.get(requestId);
    return record?.url === url ? record : undefined;
  }

  /** The downloads API has no request ID. Never guess between competing requests. */
  getForDownload(url: string): RequestRecord | null | undefined {
    const records = this.byUrl.get(url);
    if (!records) return undefined;
    if (records.size > 1) return null;
    return records.values().next().value;
  }

  /** Retire this transaction without evicting another request at the same URL. */
  claim(record: RequestRecord): boolean {
    return this.delete(record);
  }

  record(
    requestId: string,
    url: string,
    method: string,
    body: CapturedBody | null | undefined,
    now: number,
  ): void {
    const previous = this.getForRequest(url, requestId);
    if (body === undefined && previous?.pendingRedirect) {
      // Browsers may omit requestBody on the next hop of a 307/308.
      body = previous.method === method ? previous.body : null;
    }
    this.set({ requestId, url, method, body, ts: now });
  }

  recordHeaders(requestId: string, url: string, method: string, sentHeaders: CapturedRequestHeaders): void {
    const previous = this.getForRequest(url, requestId);
    const body = previous?.method === method ? previous.body : undefined;
    this.set({ requestId, url, method, body, sentHeaders, ts: sentHeaders.ts });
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
    // An observed body-preserving redirect with no usable body is not a
    // bodyless POST. Keep the original download unless the next hop supplies it.
    const body = previous?.method === method ? previous.body ?? null : null;
    this.set({ requestId, url: toUrl, method, body, pendingRedirect: true, ts: now });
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
      if (now - record.ts > 60_000) this.delete(record);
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
