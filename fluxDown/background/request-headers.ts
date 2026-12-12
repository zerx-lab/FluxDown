import type { CapturedRequestHeaders, RequestScope, RequestSource } from "./request-record";

interface Entry {
  url: string;
  sent: CapturedRequestHeaders;
  successful?: boolean;
  ambiguous: boolean;
}

const TTL_MS = 60_000;

function key(url: string, scope?: RequestScope): string {
  return scope ? `${scope.tabId}:${scope.frameId}:${url}` : url;
}

/** 两个索引共享同一份头。按 URL 查找仅供没有资源上下文的入口使用。 */
export class RequestHeaderCache {
  private readonly entries = new Map<string, Entry>();
  private readonly latest = new Map<string, Entry>();

  set(url: string, sent: CapturedRequestHeaders): void {
    const source = sent.source;
    const id = key(url, source);
    const previous = this.lookup(url, source);
    // 正文消息没有 requestId。同帧相同地址的 XHR 重叠时不能猜测正文属于哪一次。
    const ambiguous = source?.type === "xmlhttprequest" && !!previous && previous.successful === undefined &&
      previous.sent.source?.requestId !== source.requestId;
    const entry = { url, sent, ambiguous };
    this.entries.delete(id);
    this.entries.set(id, entry);
    this.latest.set(url, entry);
  }

  private lookup(url: string, scope?: RequestScope): Entry | undefined {
    const entry = scope ? this.entries.get(key(url, scope)) : this.latest.get(url);
    if (!entry || Date.now() - entry.sent.ts > TTL_MS) return;
    const source = entry.sent.source;
    if (scope?.documentId && source?.documentId && scope.documentId !== source.documentId) return;
    if (scope?.type && source?.type !== scope.type) return;
    return entry;
  }

  /** 响应头事件有浏览器请求 ID，乱序到达的旧响应不能借用新请求的头。 */
  response(details: RequestSource & { url: string; statusCode: number }): CapturedRequestHeaders | undefined {
    const entry = this.lookup(details.url, details);
    if (!entry?.sent.source || entry.sent.source.requestId !== details.requestId) return;
    const { statusCode } = details;
    entry.successful = (statusCode >= 200 && statusCode < 300) || statusCode === 304;
    return entry.successful ? entry.sent : undefined;
  }

  get(url: string, scope?: RequestScope): CapturedRequestHeaders | undefined {
    const entry = this.lookup(url, scope);
    if (!scope || !entry) return entry?.sent;
    if (entry.sent.navigationPreload || entry.successful === false) return;
    const source = entry.sent.source;
    if (source?.type === "xmlhttprequest" && (!entry.successful || entry.ambiguous || source.method !== "GET")) return;
    return entry.sent;
  }

  delete(url: string, scope?: RequestScope, expected?: CapturedRequestHeaders): void {
    const entry = this.lookup(url, scope);
    if (entry && (!expected || entry.sent === expected)) this.remove(entry);
  }

  private remove(entry: Entry): void {
    this.entries.delete(key(entry.url, entry.sent.source));
    if (this.latest.get(entry.url) === entry) this.latest.delete(entry.url);
  }

  clear(): void {
    this.entries.clear();
    this.latest.clear();
  }

  /** 高频请求只更新索引，过期和容量淘汰共用定时清理。 */
  prune(now: number): void {
    for (const entry of this.entries.values()) {
      if (now - entry.sent.ts > TTL_MS) this.remove(entry);
    }
    if (this.entries.size > 1000) {
      for (const entry of this.entries.values()) {
        if (this.entries.size <= 800) break;
        this.remove(entry);
      }
    }
  }
}
