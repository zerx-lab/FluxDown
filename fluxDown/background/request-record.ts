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
  readonly firstUrl: string;
  readonly url: string;
  readonly method: string;
  readonly body?: CapturedBody;
  readonly bodyUnavailable?: boolean;
  readonly auth?: RequestAuth;
  readonly ts: number;
  readonly consumed?: boolean;
}

export type RequestRecordCache = Map<string, RequestRecord>;
export const REQUEST_RECORD_TTL_MS = 60_000;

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
    firstUrl: previous?.firstUrl ?? url,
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
): void {
  const record = cache.get(requestId);
  if (record?.url !== networkRequestUrl(fromUrl)) return;
  const keepBody = statusCode === 307 || statusCode === 308;
  const method =
    ((statusCode === 301 || statusCode === 302) && record.method === "POST") ||
    (statusCode === 303 && record.method !== "GET" && record.method !== "HEAD")
      ? "GET"
      : record.method;
  cache.set(requestId, {
    ...record,
    url: networkRequestUrl(toUrl),
    method,
    body: keepBody ? record.body : undefined,
    bodyUnavailable: keepBody ? record.bodyUnavailable : method !== "GET" && method !== "HEAD",
    // Cookie、Authorization 等只属于实际发送的这一跳。
    auth: undefined,
    ts: now,
  });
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

  const firstUrl = evidence.firstUrl === undefined ? undefined : networkRequestUrl(evidence.firstUrl);
  let match: RequestRecord | undefined;
  let multiple = false;
  let needsReplay = false;
  for (const record of cache.values()) {
    if (now - record.ts > REQUEST_RECORD_TTL_MS) continue;
    if (firstUrl !== undefined && record.firstUrl !== firstUrl) continue;
    if (record.url !== url) {
      // 没有 finalUrl 时，已跳走的请求不能按首跳 URL 重发。
      if (evidence.finalUrlUnknown && record.firstUrl === url) return false;
      continue;
    }
    multiple ||= match !== undefined;
    needsReplay ||= needsRequestReplay(record);
    match = record;
  }
  if (multiple) return needsReplay ? false : undefined;
  return match?.bodyUnavailable ? false : match;
}

export function consumeRequestRecord(cache: RequestRecordCache, record: RequestRecord): void {
  if (cache.get(record.requestId) !== record) return;
  // 保留关联以识别短窗内的重复下载项，也避免删除后误认为另一个同 URL 的候选唯一。
  cache.set(record.requestId, { ...record, consumed: true });
}
