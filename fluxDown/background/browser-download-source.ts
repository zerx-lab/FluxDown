import type { BrowserDownloadSource } from "@/utils/native-messaging";
import { LiveEvictions, setRecent } from "./download-join-cache";

const MAX_EXPORTED_URL_LENGTH = 8_192;
const REQUEST_TTL_MS = 60_000;
const JOIN_TTL_MS = 10_000;
const DOWNLOAD_START_GRACE_MS = 1_000;
const MAX_REQUESTS = 256;
const MAX_PENDING_POLICIES = 256;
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
  requestId: string;
  tabId: number;
  at: number;
  responseAt?: number;
  finishedAt?: number;
  clickApproved?: () => boolean;
  initialUrl?: string;
  currentUrl?: string;
  pageUrl?: string;
  tabPage?: string;
  policyOrigin?: string;
  policyFromResponse?: true;
  pendingPolicy?: Promise<void>;
  /** An independently observed origin may contradict a match without authorizing it. */
  observedOrigin?: string;
  redirected: boolean;
  consumed?: boolean;
}

function requestExpiresAt(request: RequestSource): number {
  // An in-flight request is bounded by the cache size, not its time to first byte.
  return (request.responseAt ?? request.finishedAt ?? Infinity) + REQUEST_TTL_MS;
}

function couldMatchDownload(request: RequestSource, firstUrl: string | undefined, finalUrl: string, startedAt: number): boolean {
  return !request.consumed && request.currentUrl === finalUrl &&
    (request.initialUrl === undefined || ((firstUrl === undefined || request.initialUrl === firstUrl) && request.at <= startedAt)) &&
    (request.finishedAt === undefined || startedAt < request.finishedAt) &&
    (request.responseAt === undefined || startedAt <= request.responseAt + DOWNLOAD_START_GRACE_MS);
}

// Keep complete URLs for local request correlation, even when too long to export.
function httpUrl(value: string | undefined): URL | undefined {
  if (!value) return undefined;
  try {
    const url = new URL(value);
    if ((url.protocol !== "http:" && url.protocol !== "https:") || url.username || url.password) return undefined;
    url.hash = "";
    return url;
  } catch {
    return undefined;
  }
}

function exportableUrl(href: string | undefined): string | undefined {
  return href && href.length <= MAX_EXPORTED_URL_LENGTH ? href : undefined;
}

/** Browser evidence only: never use these addresses as request headers or body/cache keys. */
export class BrowserDownloadSourceCapture {
  private readonly clicks = new Map<number, { at: number; target: string; page: string; approved?: () => boolean }>();
  private readonly requests = new Map<string, RequestSource>();
  private readonly responses = new Map<string, { at: number; requestId?: string }>();
  // Keep policy evidence after optional provenance has been evicted.
  private readonly policyRequests = new Map<string, RequestSource>();
  private readonly policyResponses = new Map<string, RequestSource>();
  private readonly evictedRequests = new LiveEvictions();
  private readonly evictedDownloadUrls = new LiveEvictions();
  private readonly unknownPolicyStarts = new LiveEvictions();
  private pendingPolicyLookups = 0;

  constructor(private readonly now: () => number = () => Date.now()) {}

  clear(): void {
    this.clicks.clear();
    this.requests.clear();
    this.responses.clear();
    this.policyRequests.clear();
    this.policyResponses.clear();
    this.evictedRequests.clear();
    this.evictedDownloadUrls.clear();
    this.unknownPolicyStarts.clear();
  }

  pruneExpired(): void {
    const now = this.now();
    for (const [tabId, click] of this.clicks) {
      if (now - click.at >= JOIN_TTL_MS) this.clicks.delete(tabId);
    }
    for (const [id, request] of this.requests) {
      if (now >= requestExpiresAt(request)) this.requests.delete(id);
    }
    for (const [id, request] of this.policyRequests) {
      if (now >= requestExpiresAt(request)) this.policyRequests.delete(id);
    }
    for (const [url, response] of this.responses) {
      if (now - response.at >= JOIN_TTL_MS) this.responses.delete(url);
    }
    for (const [id, request] of this.policyResponses) {
      if (now - request.responseAt! < JOIN_TTL_MS) continue;
      this.policyResponses.delete(id);
      if (!this.requests.has(id)) this.rememberLostPolicy(request, now);
    }
  }

  rememberClick(tabId: number, href: string, senderUrl: string, approved?: () => boolean): void {
    this.clicks.delete(tabId);
    const target = httpUrl(href)?.href;
    const page = exportableUrl(httpUrl(senderUrl)?.href);
    if (target && page) setRecent(this.clicks, MAX_JOINS, tabId, { at: this.now(), target, page, approved });
  }

  beginRequest(event: BeginEvent, currentTabPage?: string): void {
    const { requestId, tabId } = event;
    if (this.requests.has(requestId) || this.policyRequests.has(requestId)) return;
    const now = this.now();
    // An evicted request can report another onBeforeRequest at its redirect destination.
    if (this.evictedRequests.has(requestId, now)) return;
    const url = httpUrl(event.url)?.href;
    let pageUrl: string | undefined;
    let tabPage: string | undefined;
    let policyOrigin: string | undefined;
    let observedOrigin: string | undefined;
    let clickApproved: (() => boolean) | undefined;
    if (tabId >= 0) {
      // For frame navigations, Firefox documentUrl can be the containing page, not the source.
      const browserPage = httpUrl(event.originUrl ?? (event.type === "other" ? event.documentUrl : undefined));
      pageUrl = exportableUrl(browserPage?.href);
      const topLevel = event.frameId === 0 && event.type !== "sub_frame";
      const policyNavigation = event.type === "main_frame";
      const page = policyNavigation || (!browserPage && topLevel) ? httpUrl(currentTabPage) : undefined;
      const origin = browserPage ? undefined : httpUrl(event.initiator)?.origin;
      // At startup the tab snapshot may not be restored yet. An explicit webRequest
      // initiator can identify the site without inventing a page URL.
      if (policyNavigation) policyOrigin = page?.origin ?? browserPage?.origin ?? origin;
      observedOrigin = policyOrigin ?? browserPage?.origin ?? origin;
      if (!browserPage && topLevel) {
        if (origin && origin === page?.origin) tabPage = exportableUrl(page.href);
        const click = this.clicks.get(tabId);
        if (event.type === "main_frame" || click?.target === url) this.clicks.delete(tabId);
        if (click && click.target === url && now - click.at < JOIN_TTL_MS &&
            origin === httpUrl(click.page)?.origin && (!currentTabPage || tabPage === click.page)) {
          pageUrl = click.page;
          clickApproved = click.approved;
        }
      }
    }
    this.storeRequest({
      requestId, tabId, at: now, initialUrl: url, currentUrl: url, pageUrl, tabPage, policyOrigin, observedOrigin, redirected: false, clickApproved,
    }, now);
  }

  observeRedirect(event: RequestEvent, redirectUrl: string): void {
    const now = this.now();
    const request = this.requests.get(event.requestId) ?? this.policyRequests.get(event.requestId);
    const currentUrl = httpUrl(redirectUrl)?.href;
    if (request && now < requestExpiresAt(request) && request.tabId === event.tabId &&
        request.currentUrl === httpUrl(event.url)?.href) {
      request.currentUrl = currentUrl;
      request.redirected = true;
    } else {
      // A later onBeforeRequest must not mistake the redirect target for the first hop.
      this.policyRequests.delete(event.requestId);
      this.storeRequest({ requestId: event.requestId, tabId: event.tabId, at: now, currentUrl, redirected: true }, now);
    }
  }

  observeResponse(
    event: RequestEvent,
    policyAttachment = false,
    responsePage?: () => string | undefined | Promise<string | undefined>,
  ): void {
    const url = httpUrl(event.url)?.href;
    if (!url) return;
    const at = this.now();
    const candidate = this.requests.get(event.requestId) ?? this.policyRequests.get(event.requestId) ??
      this.policyResponses.get(event.requestId);
    let request = candidate?.tabId === event.tabId && candidate.currentUrl === url ? candidate : undefined;
    if (request?.consumed) return;
    if (policyAttachment && !request?.policyOrigin && !request?.pendingPolicy && responsePage) {
      // Even if the first URL is known, the source site's policy may be missing.
      // A response-time tab lookup can establish a possible exclusion, never provenance or approval.
      const page = responsePage();
      const origin = typeof page === "string" ? httpUrl(page)?.origin : undefined;
      if (origin || page instanceof Promise) {
        const fallback: RequestSource = request ?? {
          requestId: event.requestId, tabId: event.tabId, at, currentUrl: url, redirected: false,
        };
        request = fallback;
        fallback.policyFromResponse = true;
        fallback.policyOrigin = origin;
        if (page instanceof Promise) {
          this.pendingPolicyLookups++;
          fallback.pendingPolicy = page.then((pageUrl) => {
            fallback.policyOrigin = httpUrl(pageUrl)?.origin;
            fallback.pendingPolicy = undefined;
            this.pendingPolicyLookups--;
          });
        }
      }
    }
    if (request) {
      request.responseAt = at;
    } else {
      // Without the request start, this response could belong to any earlier matching item.
      this.unknownPolicyStarts.remember(url, at + DOWNLOAD_START_GRACE_MS + 1);
    }
    if (policyAttachment && (request?.policyOrigin || request?.pendingPolicy)) {
      this.policyRequests.delete(event.requestId);
      const evicted = setRecent(this.policyResponses, MAX_REQUESTS, event.requestId, request);
      if (evicted && !this.requests.has(evicted[0])) this.rememberLostPolicy(evicted[1], at);
    }

    const previous = this.responses.get(url);
    const ambiguous = previous !== undefined && at - previous.at < JOIN_TTL_MS && previous.requestId !== event.requestId;

    const evicted = setRecent(this.responses, MAX_JOINS, url, { at, requestId: ambiguous ? undefined : event.requestId });
    if (evicted && at - evicted[1].at < JOIN_TTL_MS &&
        (!evicted[1].requestId || !this.policyResponses.has(evicted[1].requestId))) {
      this.evictedDownloadUrls.remember(evicted[0], evicted[1].at + JOIN_TTL_MS);
    }
  }

  finishRequest(requestId: string): void {
    const request = this.requests.get(requestId) ?? this.policyRequests.get(requestId);
    if (request && request.responseAt === undefined) request.finishedAt = this.now();
  }

  takeNavigation(event: RequestEvent): BrowserDownloadSource | undefined {
    const request = this.requests.get(event.requestId);
    const url = httpUrl(event.url)?.href;
    if (!url || !request || request.tabId !== event.tabId || request.currentUrl !== url) return undefined;
    return this.take(request);
  }

  /** Wait for response-time tab lookups before deciding whether to intercept. */
  pendingDownloadPolicy(finalUrl: string): Promise<unknown> | undefined {
    if (this.pendingPolicyLookups === 0) return undefined;
    const url = httpUrl(finalUrl)?.href;
    let pending: Promise<void>[] | undefined;
    for (const response of this.policyResponses.values()) {
      if (response.currentUrl === url && response.pendingPolicy) (pending ??= []).push(response.pendingPolicy);
    }
    return pending?.length === 1 ? pending[0] : pending && Promise.all(pending);
  }

  /** A possible site exclusion need not identify the initiating request. */
  peekDownloadPolicy(originalUrl: string | undefined, finalUrl: string, startTime: string): { origin: string; exact: boolean } | undefined {
    const match = this.matchPolicyDownload(originalUrl, finalUrl, startTime);
    if (typeof match === "string") return { origin: match, exact: false };
    if (match) return { origin: match.policyOrigin!, exact: !match.policyFromResponse };
  }

  peekDownloadPage(originalUrl: string | undefined, finalUrl: string, referrer: string | undefined, startTime: string): string | undefined {
    const request = this.matchDownload(originalUrl, finalUrl, startTime);
    return request && this.sourcePage(request, referrer);
  }

  takeDownload(
    originalUrl: string | undefined, finalUrl: string, referrer: string | undefined, startTime: string, expectedRequestId?: string,
  ): BrowserDownloadSource | undefined {
    const request = this.matchDownload(originalUrl, finalUrl, startTime);
    if (request) return expectedRequestId === undefined || request.requestId === expectedRequestId
      ? this.take(request, referrer) : undefined;
    if (expectedRequestId !== undefined) return undefined;
    const policy = this.matchPolicyDownload(originalUrl, finalUrl, startTime);
    if (typeof policy === "object") this.retire(policy);
    return undefined;
  }

  /** A final browser release consumes only a uniquely matched request, even without exportable provenance. */
  retireDownload(originalUrl: string | undefined, finalUrl: string, startTime: string): void {
    const policy = this.matchPolicyDownload(originalUrl, finalUrl, startTime);
    if (typeof policy === "string") return;
    const request = policy ?? this.matchDownload(originalUrl, finalUrl, startTime);
    if (request) this.retire(request);
  }

  private matchDownload(originalUrl: string | undefined, finalUrl: string, startTime: string): RequestSource | undefined {
    const firstUrl = httpUrl(originalUrl)?.href;
    const url = httpUrl(finalUrl)?.href;
    const now = this.now();
    const startedAt = Date.parse(startTime);
    if ((originalUrl !== undefined && !firstUrl) || !url || !Number.isFinite(startedAt) ||
        this.evictedDownloadUrls.has(url, now) || this.unknownPolicyStarts.has(url, startedAt)) {
      return undefined;
    }
    const response = this.responses.get(url);
    if (!response?.requestId || now - response.at >= JOIN_TTL_MS) return undefined;
    const request = this.requests.get(response.requestId);
    if (!request?.initialUrl || request.responseAt !== response.at ||
        !couldMatchDownload(request, firstUrl, url, startedAt)) return undefined;

    for (const other of this.requests.values()) {
      if (other !== request && couldMatchDownload(other, firstUrl, url, startedAt)) return undefined;
    }
    for (const other of this.policyRequests.values()) {
      if (couldMatchDownload(other, firstUrl, url, startedAt)) return undefined;
    }
    for (const other of this.policyResponses.values()) {
      if (other !== request && couldMatchDownload(other, firstUrl, url, startedAt)) return undefined;
    }
    return request;
  }

  // Without an exact match, the origin is evidence for a possible exclusion only.
  private matchPolicyDownload(originalUrl: string | undefined, finalUrl: string, startTime: string): RequestSource | string | undefined {
    const firstUrl = httpUrl(originalUrl)?.href;
    const url = httpUrl(finalUrl)?.href;
    const startedAt = Date.parse(startTime);
    if ((originalUrl !== undefined && !firstUrl) || !url || !Number.isFinite(startedAt) ||
        this.unknownPolicyStarts.has(url, startedAt)) return undefined;
    const now = this.now();
    let response: RequestSource | undefined;
    for (const candidate of this.policyResponses.values()) {
      if (candidate.policyOrigin && now - candidate.responseAt! < JOIN_TTL_MS &&
          couldMatchDownload(candidate, firstUrl, url, startedAt)) {
        response = candidate;
        break;
      }
    }
    if (!response?.policyOrigin) return undefined;
    const origin = response.policyOrigin;

    let exact = response.initialUrl !== undefined;
    for (const other of this.policyResponses.values()) {
      if (other === response || !couldMatchDownload(other, firstUrl, url, startedAt)) continue;
      if (other.policyOrigin !== origin) return undefined;
      exact = false;
    }
    for (const other of this.requests.values()) {
      if (this.policyResponses.has(other.requestId) || !couldMatchDownload(other, firstUrl, url, startedAt)) continue;
      if (other.observedOrigin && other.observedOrigin !== origin) return undefined;
      exact = false;
    }
    for (const other of this.policyRequests.values()) {
      if (!couldMatchDownload(other, firstUrl, url, startedAt)) continue;
      if (other.policyOrigin !== origin) return undefined;
      exact = false;
    }
    return exact ? response : origin;
  }

  private storeRequest(request: RequestSource, now: number): void {
    const evicted = setRecent(this.requests, MAX_REQUESTS, request.requestId, request);
    if (!evicted) return;
    const [, lost] = evicted;
    // Keep only the request correlation and policy origin, not optional source evidence.
    lost.pageUrl = lost.tabPage = lost.clickApproved = undefined;
    if (lost.policyOrigin && lost.initialUrl && !lost.consumed &&
        lost.responseAt === undefined && lost.finishedAt === undefined) {
      const discarded = setRecent(this.policyRequests, MAX_PENDING_POLICIES, lost.requestId, lost);
      if (discarded) this.rememberLostRequest(discarded[1], now);
    }
    this.rememberLostRequest(lost, now);
  }

  private rememberLostRequest(lost: RequestSource, now: number): void {
    const until = requestExpiresAt(lost);
    const evictionExpiresAt = until === Infinity ? now + REQUEST_TTL_MS : until;
    if (now >= evictionExpiresAt) return;
    this.evictedRequests.remember(lost.requestId, evictionExpiresAt);
    if (!this.policyRequests.has(lost.requestId) && !this.policyResponses.has(lost.requestId)) {
      this.rememberLostPolicy(lost, now);
      if (lost.currentUrl && !lost.consumed && lost.finishedAt === undefined) {
        this.evictedDownloadUrls.remember(lost.currentUrl, evictionExpiresAt);
      }
    }
  }

  private rememberLostPolicy(lost: RequestSource, now: number): void {
    if (!lost.currentUrl || lost.consumed) return;
    // Compare against the DownloadItem's start, not the later policy decision time.
    const until = lost.responseAt === undefined
      ? lost.finishedAt ?? now + REQUEST_TTL_MS
      : lost.responseAt + DOWNLOAD_START_GRACE_MS + 1;
    this.unknownPolicyStarts.remember(lost.currentUrl, until);
  }

  private sourcePage(request: RequestSource, referrer?: string): string | undefined {
    if (request.pageUrl && request.clickApproved?.() !== false) return request.pageUrl;
    // A referrer is not source evidence on its own, even if it shares the tab's origin.
    if (!request.tabPage || request.tabPage !== httpUrl(referrer)?.href) return undefined;
    return request.tabPage;
  }

  private retire(request: RequestSource): void {
    request.consumed = true;
    const url = request.currentUrl;
    if (url && this.responses.get(url)?.requestId === request.requestId) this.responses.delete(url);
    this.policyResponses.delete(request.requestId);
  }

  private take(request: RequestSource, referrer?: string): BrowserDownloadSource | undefined {
    if (request.consumed || this.now() >= requestExpiresAt(request)) return undefined;
    this.retire(request);
    const pageUrl = this.sourcePage(request, referrer);
    const firstUrl = request.redirected ? exportableUrl(request.initialUrl) : undefined;
    if (!pageUrl && !firstUrl) return undefined;
    return { ...(pageUrl ? { pageUrl } : {}), ...(firstUrl ? { firstUrl } : {}) };
  }
}

export const browserDownloadSource = new BrowserDownloadSourceCapture();
