import type { BrowserDownloadSource } from "@/utils/native-messaging";

const MAX_URL_LENGTH = 8_192;
const REQUEST_TTL_MS = 60_000;
const JOIN_TTL_MS = 10_000;
const DOWNLOAD_START_GRACE_MS = 1_000;
const MAX_REQUESTS = 256;
const MAX_JOINS = 64;

interface RequestEvent {
  requestId: string;
  tabId: number;
  url: string;
}

interface BeginEvent extends RequestEvent {
  type: string;
  frameId: number;
  originUrl?: string; // Firefox's triggering document, not an HTTP header.
  documentUrl?: string;
  initiator?: string; // Chromium supplies only the origin.
}

interface RequestSource {
  tabId: number;
  at: number;
  initialUrl?: string;
  currentUrl?: string;
  pageUrl?: string;
  tabPage?: string;
  redirected: boolean;
  consumed?: boolean;
}

function sourceUrl(value: string | undefined): URL | undefined {
  if (!value || value.length > MAX_URL_LENGTH) return undefined;
  try {
    const url = new URL(value);
    if ((url.protocol !== "http:" && url.protocol !== "https:") || url.username || url.password) return undefined;
    url.hash = "";
    return url.href.length <= MAX_URL_LENGTH ? url : undefined;
  } catch {
    return undefined;
  }
}

function setRecent<K, V>(map: Map<K, V>, limit: number, key: K, value: V): V | undefined {
  map.delete(key);
  let evicted: V | undefined;
  if (map.size === limit) {
    const oldest = map.keys().next();
    if (!oldest.done) {
      evicted = map.get(oldest.value);
      map.delete(oldest.value);
    }
  }
  map.set(key, value);
  return evicted;
}

/** Browser evidence only: never use these addresses as request headers or body/cache keys. */
export class BrowserDownloadSourceCapture {
  private readonly clicks = new Map<number, { at: number; target: string; page: string }>();
  private readonly requests = new Map<string, RequestSource>();
  private readonly responses = new Map<string, { at: number; requestId?: string }>();
  private requestsOverflowUntil = 0;
  private responsesOverflowUntil = 0;

  constructor(private readonly now: () => number = Date.now) {}

  clear(): void {
    this.clicks.clear();
    this.requests.clear();
    this.responses.clear();
    this.requestsOverflowUntil = 0;
    this.responsesOverflowUntil = 0;
  }

  pruneExpired(): void {
    const now = this.now();
    for (const [tabId, click] of this.clicks) {
      if (now - click.at >= JOIN_TTL_MS) this.clicks.delete(tabId);
    }
    for (const [id, request] of this.requests) {
      if (now - request.at >= REQUEST_TTL_MS) this.requests.delete(id);
    }
    for (const [url, response] of this.responses) {
      if (now - response.at >= JOIN_TTL_MS) this.responses.delete(url);
    }
  }

  rememberClick(tabId: number, href: string, senderUrl: string): void {
    this.clicks.delete(tabId);
    const target = sourceUrl(href)?.href;
    const page = sourceUrl(senderUrl)?.href;
    if (target && page) setRecent(this.clicks, MAX_JOINS, tabId, { at: this.now(), target, page });
  }

  beginRequest(event: BeginEvent, currentTabPage?: string): void {
    const { requestId, tabId } = event;
    if (this.requests.has(requestId)) return;
    const now = this.now();
    const url = sourceUrl(event.url)?.href;
    let pageUrl: string | undefined;
    let tabPage: string | undefined;
    if (tabId >= 0 && now >= this.requestsOverflowUntil) {
      // For frame navigations, Firefox documentUrl can be the containing page, not the source.
      pageUrl = sourceUrl(event.originUrl ?? (event.type === "other" ? event.documentUrl : undefined))?.href;
      if (!pageUrl && event.frameId === 0 && event.type !== "sub_frame") {
        const origin = sourceUrl(event.initiator)?.origin;
        const page = sourceUrl(currentTabPage);
        if (origin && origin === page?.origin) tabPage = page.href;
        const click = this.clicks.get(tabId);
        if (event.type === "main_frame" || click?.target === url) this.clicks.delete(tabId);
        if (click && click.target === url && now - click.at < JOIN_TTL_MS &&
            origin === sourceUrl(click.page)?.origin && (!currentTabPage || tabPage === click.page)) {
          pageUrl = click.page;
        }
      }
    }
    this.storeRequest(requestId, {
      tabId, at: now, initialUrl: now >= this.requestsOverflowUntil ? url : undefined,
      currentUrl: url, pageUrl, tabPage, redirected: false,
    });
  }

  observeRedirect(event: RequestEvent, redirectUrl: string): void {
    const now = this.now();
    const request = this.requests.get(event.requestId);
    const currentUrl = sourceUrl(redirectUrl)?.href;
    if (request && now - request.at < REQUEST_TTL_MS && request.tabId === event.tabId &&
        request.currentUrl === sourceUrl(event.url)?.href) {
      request.currentUrl = currentUrl;
      request.redirected = true;
    } else {
      // A later onBeforeRequest must not mistake the redirect target for the first hop.
      this.storeRequest(event.requestId, { tabId: event.tabId, at: now, currentUrl, redirected: true });
    }
  }

  observeResponse(event: RequestEvent): void {
    const url = sourceUrl(event.url)?.href;
    if (!url) return;
    const at = this.now();
    const previous = this.responses.get(url);
    const ambiguous = previous && at - previous.at < JOIN_TTL_MS && previous.requestId !== event.requestId;
    const evicted = setRecent(this.responses, MAX_JOINS, url, { at, requestId: ambiguous ? undefined : event.requestId });
    if (evicted) this.responsesOverflowUntil = Math.max(this.responsesOverflowUntil, evicted.at + JOIN_TTL_MS);
  }

  takeNavigation(event: RequestEvent): BrowserDownloadSource | undefined {
    const request = this.requests.get(event.requestId);
    const url = sourceUrl(event.url)?.href;
    if (!url || !request || request.tabId !== event.tabId || request.currentUrl !== url) return undefined;
    return this.take(request);
  }

  takeDownload(originalUrl: string, finalUrl: string, referrer: string | undefined, startTime: string): BrowserDownloadSource | undefined {
    const url = sourceUrl(finalUrl)?.href;
    const now = this.now();
    if (!url || now < this.responsesOverflowUntil) return undefined;
    const response = this.responses.get(url);
    if (!response?.requestId || now - response.at >= JOIN_TTL_MS) return undefined;
    const request = this.requests.get(response.requestId);
    if (!request?.initialUrl || request.initialUrl !== sourceUrl(originalUrl)?.href || request.currentUrl !== url) return undefined;
    const startedAt = Date.parse(startTime);
    // Keep metadata available while interception waits, not for a later download of the same URL.
    if (!(startedAt >= request.at && startedAt <= response.at + DOWNLOAD_START_GRACE_MS)) return undefined;
    return this.take(request, referrer);
  }

  private storeRequest(id: string, request: RequestSource): void {
    const evicted = setRecent(this.requests, MAX_REQUESTS, id, request);
    if (evicted) this.requestsOverflowUntil = Math.max(this.requestsOverflowUntil, evicted.at + REQUEST_TTL_MS);
  }

  private take(request: RequestSource, referrer?: string): BrowserDownloadSource | undefined {
    if (request.consumed || this.now() - request.at >= REQUEST_TTL_MS) return undefined;
    request.consumed = true;
    // A referrer is not source evidence on its own, even if it shares the tab's origin.
    const pageUrl = request.pageUrl ?? (request.tabPage && request.tabPage === sourceUrl(referrer)?.href ? request.tabPage : undefined);
    const firstUrl = request.redirected ? request.initialUrl : undefined;
    if (!pageUrl && !firstUrl) return undefined;
    return { ...(pageUrl ? { pageUrl } : {}), ...(firstUrl ? { firstUrl } : {}) };
  }
}

export const browserDownloadSource = new BrowserDownloadSourceCapture();
