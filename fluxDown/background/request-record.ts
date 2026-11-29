/**
 * 导航请求事务：webRequest 的 requestId 跨重定向不变；它与 downloads 的 id 无关。
 * webRequest 监听接线见 `request-cache.ts`。
 */

export type CapturedBody =
  | { kind: "formData"; fields: Record<string, string[]> }
  | { kind: "raw"; bytesB64: string; contentType?: string };

export interface RequestAuth {
  cookies: string;
  headers: Record<string, string>;
}

export interface RequestRecord {
  readonly requestId: string;
  readonly firstUrl: string | undefined;
  readonly url: string;
  readonly method: string;
  readonly body?: CapturedBody;
  readonly bodyUnavailable?: boolean;
  readonly auth?: RequestAuth;
  readonly ts: number;
  readonly consumed?: boolean;
}

export const MAX_GET_REQUEST_RECORDS = 400;
export const MAX_REPLAY_REQUEST_RECORDS = 100;
export const MAX_LOST_REQUEST_RECORDS = 800; // 每类只保留 URL、方法与事务标识，不保留请求体或认证头。
export const REQUEST_RECORD_TTL_MS = 60_000;

/**
 * GET 和需要重放的记录分别限容。淘汰完整快照并不意味着下载已不是该事务；
 * 先保留精确的关联线索，连线索也溢出时，在剩余关联窗口内放行无法排除的下载项。
 */
export class RequestRecordCache {
  private readonly gets = new Map<string, RequestRecord>();
  private readonly replays = new Map<string, RequestRecord>();
  private readonly lostGets = new Map<string, RequestRecord>();
  private readonly lostReplays = new Map<string, RequestRecord>();
  private lostGetUntil = -Infinity;
  private lostReplayUntil = -Infinity;
  private lostRedirectUntil = -Infinity;

  get(id: string): RequestRecord | undefined {
    return this.replays.get(id) ?? this.gets.get(id) ?? this.lostReplays.get(id) ?? this.lostGets.get(id);
  }

  set(id: string, record: RequestRecord): void {
    const wasLost = this.lostReplays.delete(id) || this.lostGets.delete(id);
    // 307/308 后浏览器可能重新提供完整正文；该快照可以取代丢失标记。
    if (wasLost && (record.body === undefined || record.bodyUnavailable)) {
      this.rememberLoss(record);
      return;
    }
    this.replays.delete(id);
    this.gets.delete(id);
    const replay = needsRequestReplay(record);
    const records = replay ? this.replays : this.gets;
    records.set(id, record);
    if (records.size <= (replay ? MAX_REPLAY_REQUEST_RECORDS : MAX_GET_REQUEST_RECORDS)) return;
    const oldest = records.values().next().value!;
    records.delete(oldest.requestId);
    this.rememberLoss(oldest);
  }

  delete(id: string): void {
    this.replays.delete(id);
    this.gets.delete(id);
    this.lostReplays.delete(id);
    this.lostGets.delete(id);
  }

  clear(): void {
    this.replays.clear();
    this.gets.clear();
    this.lostReplays.clear();
    this.lostGets.clear();
    this.lostGetUntil = this.lostReplayUntil = this.lostRedirectUntil = -Infinity;
  }

  *values(): IterableIterator<RequestRecord> {
    yield* this.replays.values();
    yield* this.gets.values();
    yield* this.lostReplays.values();
    yield* this.lostGets.values();
  }

  hasUnknownCandidates(now: number, replay: boolean, finalUrlUnknown: boolean): boolean {
    return now <= this.lostReplayUntil || (replay && now <= this.lostGetUntil) ||
      (finalUrlUnknown && now <= this.lostRedirectUntil);
  }

  prune(now: number): void {
    for (const lost of [this.lostReplays, this.lostGets]) {
      for (const [id, record] of lost) {
        if (now - record.ts > REQUEST_RECORD_TTL_MS) lost.delete(id);
      }
    }
    for (const records of [this.replays, this.gets]) {
      for (const [id, record] of records) {
        if (now - record.ts <= REQUEST_RECORD_TTL_MS) continue;
        records.delete(id);
        // 丢弃过期的回放数据，但给稍晚到达的下载项留出一段只用于放行的关联窗口。
        if ((needsRequestReplay(record) || record.firstUrl !== record.url) &&
            now - record.ts <= 2 * REQUEST_RECORD_TTL_MS) {
          this.rememberLoss({ ...record, ts: record.ts + REQUEST_RECORD_TTL_MS });
        }
      }
    }
  }

  private rememberLoss(record: RequestRecord): void {
    const replay = needsRequestReplay(record);
    const lost = replay ? this.lostReplays : this.lostGets;
    const { requestId, url, firstUrl, method, ts, consumed } = record;
    lost.set(requestId, { requestId, url, firstUrl, method, ts, consumed, bodyUnavailable: replay });
    if (lost.size <= MAX_LOST_REQUEST_RECORDS) return;
    const oldest = lost.values().next().value!;
    lost.delete(oldest.requestId);
    const until = oldest.ts + REQUEST_RECORD_TTL_MS;
    if (replay) this.lostReplayUntil = Math.max(this.lostReplayUntil, until);
    else this.lostGetUntil = Math.max(this.lostGetUntil, until);
    if (oldest.firstUrl !== oldest.url) this.lostRedirectUntil = Math.max(this.lostRedirectUntil, until);
  }
}

/** A fragment belongs to the download URL but is not part of the HTTP request. */
export function networkRequestUrl(url: string): string {
  const fragment = url.indexOf("#");
  return fragment < 0 ? url : url.slice(0, fragment);
}

export function recordCapturedRequest(
  cache: RequestRecordCache,
  requestId: string,
  url: string,
  method: string,
  body: CapturedBody | undefined,
  now: number,
  bodyUnavailable = false,
): void {
  url = networkRequestUrl(url);
  const previous = cache.get(requestId);
  // 307/308 的下一跳可能不给 requestBody。只沿用同一 requestId、
  // 同一目标及方法的快照，不从另一条同 URL 的请求取体。
  const sameHop = previous?.url === url && previous.method === method;
  const missedRedirect = previous !== undefined && previous.url !== url && method !== "GET" && method !== "HEAD";
  cache.set(requestId, {
    requestId,
    firstUrl: previous ? previous.firstUrl : url,
    url,
    method,
    body: body ?? (sameHop && !bodyUnavailable ? previous.body : undefined),
    bodyUnavailable: !body && (bodyUnavailable || missedRedirect || (sameHop && previous.bodyUnavailable)),
    auth: sameHop ? previous.auth : undefined,
    ts: now,
    consumed: previous?.consumed,
  });
}

export function carryAcrossRedirect(
  cache: RequestRecordCache,
  requestId: string,
  fromUrl: string,
  toUrl: string,
  statusCode: number,
  now: number,
  observedMethod?: string,
): void {
  const record = cache.get(requestId);
  fromUrl = networkRequestUrl(fromUrl);
  if (record && record.url !== fromUrl) return;
  const fromMethod = record?.method ?? observedMethod;
  if (fromMethod === undefined || fromMethod === "OPTIONS") return;
  const keepBody = statusCode === 307 || statusCode === 308;
  const method =
    ((statusCode === 301 || statusCode === 302) && fromMethod === "POST") ||
    (statusCode === 303 && fromMethod !== "GET" && fromMethod !== "HEAD")
      ? "GET"
      : fromMethod;
  cache.set(requestId, {
    requestId,
    firstUrl: record?.firstUrl,
    url: networkRequestUrl(toUrl),
    method,
    body: keepBody ? record?.body : undefined,
    bodyUnavailable: keepBody && record ? record.bodyUnavailable : method !== "GET" && method !== "HEAD",
    // Cookie、Authorization 等只属于实际发送的这一跳。
    auth: undefined,
    ts: now,
    consumed: record?.consumed,
  });
}

/** 响应/结束事件可能在很晚才到达；缺失的非 GET 首跳从后续事件无法恢复。 */
export function observeRequestHop(
  cache: RequestRecordCache, requestId: string, url: string, method: string, now: number,
): void {
  if (method === "OPTIONS") return;
  url = networkRequestUrl(url);
  const record = cache.get(requestId);
  if (record?.url === url && record.method === method) {
    cache.set(requestId, { ...record, ts: now });
  } else if (method !== "GET") {
    cache.set(requestId, {
      requestId, firstUrl: record?.firstUrl, url, method, ts: now, bodyUnavailable: true, consumed: record?.consumed,
    });
  }
}

interface CompletedRequest {
  requestId: string;
  url: string;
  method: string;
  type: string;
  statusCode: number;
  responseHeaders?: readonly { name: string; value?: string }[];
}

export function isNoContentWithoutDisposition(
  statusCode: number,
  headers: readonly { name: string }[],
): boolean {
  return statusCode === 204 && !headers.some(({ name }) => name.toLowerCase() === "content-disposition");
}

function isNonDownloadNavigation(details: CompletedRequest): boolean {
  if ((details.type !== "main_frame" && details.type !== "sub_frame") || !details.responseHeaders ||
      details.statusCode < 200 || details.statusCode >= 300 || details.statusCode === 206) return false;
  if (isNoContentWithoutDisposition(details.statusCode, details.responseHeaders)) return true;
  let contentType: string | undefined;
  let hasDisposition = false;
  for (const { name, value } of details.responseHeaders) {
    switch (name.toLowerCase()) {
      case "content-disposition":
        // 附件、非标准、重复或不可见的处置头都不能作为非下载证据。
        if (hasDisposition || value?.trim().toLowerCase() !== "inline") return false;
        hasDisposition = true;
        break;
      case "content-type":
        if (contentType !== undefined || !value || value.includes(",")) return false;
        contentType = value.split(";", 1)[0].trim().toLowerCase();
        break;
    }
  }
  return contentType === "text/html" || contentType === "application/xhtml+xml" ||
    (contentType === undefined && (details.statusCode === 204 || details.statusCode === 205));
}

/** 完成下载响应也会收到 onCompleted，只有明确的普通导航响应才能从候选中退役。 */
export function completeRequest(
  cache: RequestRecordCache, details: CompletedRequest, now: number,
): void {
  const { requestId, url, method } = details;
  if (isNonDownloadNavigation(details)) {
    const record = cache.get(requestId);
    if (!record || record.url !== networkRequestUrl(url) || record.method !== method) return;
    if (!record.consumed) {
      cache.delete(requestId);
      return;
    }
  }
  observeRequestHop(cache, requestId, url, method, now);
}

export function needsRequestReplay(record: RequestRecord): boolean {
  return record.method !== "GET" || record.body !== undefined || record.bodyUnavailable === true;
}

export type DownloadRequestEvidence =
  | { url: string; firstUrl?: string; finalUrlUnknown?: boolean }
  | { url: string; requestId: string; method: string };

/**
 * Firefox blocking 直接有 requestId；下载项只有 URL、没有 webRequest id。
 * Chromium 用实际首跳与终点缩小候选，Firefox 下载项只能用其 URL。
 * `false` 表示不能无损关联或重放：调用方不得取消浏览器下载。
 */
export function matchDownloadRequest(
  cache: RequestRecordCache,
  evidence: DownloadRequestEvidence,
  now = Date.now(),
): RequestRecord | undefined | false {
  const url = networkRequestUrl(evidence.url);
  if ("requestId" in evidence) {
    const record = cache.get(evidence.requestId);
    if (record?.url === url && record.method === evidence.method && now - record.ts <= REQUEST_RECORD_TTL_MS) {
      return record.bodyUnavailable ? false : record;
    }
    return evidence.method === "GET" ? undefined : false;
  }
  cache.prune(now);

  const firstUrl = evidence.firstUrl === undefined ? undefined : networkRequestUrl(evidence.firstUrl);
  let match: RequestRecord | undefined;
  let multiple = false;
  let needsReplay = false;
  for (const record of cache.values()) {
    if (firstUrl !== undefined && record.firstUrl !== undefined && record.firstUrl !== firstUrl) continue;
    if (record.url !== url) {
      // 没有 finalUrl 时，已跳走的请求不能按首跳 URL 重发。
      if (evidence.finalUrlUnknown && (record.firstUrl === url || record.firstUrl === undefined)) return false;
      continue;
    }
    multiple ||= match !== undefined;
    needsReplay ||= needsRequestReplay(record);
    match = record;
  }
  if (cache.hasUnknownCandidates(now, needsReplay, evidence.finalUrlUnknown === true)) return false;
  if (multiple) return needsReplay ? false : undefined;
  return match && (match.bodyUnavailable || (match.firstUrl === undefined && needsReplay)) ? false : match;
}

export function consumeRequestRecord(cache: RequestRecordCache, record: RequestRecord): void {
  if (cache.get(record.requestId) !== record) return;
  // 保留关联以识别短窗内的重复下载项，也避免删除后误认为另一个同 URL 的候选唯一。
  cache.set(record.requestId, { ...record, consumed: true });
}
