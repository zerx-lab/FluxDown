import { MAX_DOWNLOAD_HINT_URL_LENGTH, normalizeDownloadNameHints } from "@/utils/download-name-hints";
import type { DownloadNameHints } from "@/utils/download-name-hints";
import { LiveEvictions, setRecent } from "./download-join-cache";

const CLICK_TTL_MS = 10_000;
const RESPONSE_TTL_MS = 5_000;
const MAX_ENTRIES = 64;

interface ClickHint {
  tabId: number;
  href: string;
  page: string;
  at: number;
  hints: DownloadNameHints;
  tabPage?: string;
  approved?: () => boolean;
}

function httpPage(value: string | undefined): URL | undefined {
  if (!value || value.length > MAX_DOWNLOAD_HINT_URL_LENGTH) return undefined;
  try {
    const url = new URL(value);
    if (url.protocol !== "https:" && url.protocol !== "http:") return undefined;
    // Referer never includes a fragment; do not perform this normalization on download hrefs.
    url.hash = "";
    return url;
  } catch {
    return undefined;
  }
}

/** In-memory join: trusted content click → browser request → browser download. */
export class DownloadNameHintCapture {
  private readonly clicks = new Map<number, ClickHint>();
  private readonly requests = new Map<string, ClickHint>();
  private readonly responses = new Map<string, { at: number; requestId?: string; tabId: number }>();
  private readonly evictedResponses = new LiveEvictions();
  private readonly redirects = new Map<string, number>();
  private redirectsOverflowUntil = 0;

  constructor(private readonly now: () => number = Date.now) {}

  clear(): void {
    this.clicks.clear();
    this.requests.clear();
    this.responses.clear();
    this.evictedResponses.clear();
    this.redirects.clear();
    this.redirectsOverflowUntil = 0;
  }

  pruneExpired(): void {
    const now = this.now();
    for (const [tabId, click] of this.clicks) {
      if (now - click.at >= CLICK_TTL_MS) this.clicks.delete(tabId);
    }
    for (const [requestId, click] of this.requests) {
      if (now - click.at >= CLICK_TTL_MS) this.requests.delete(requestId);
    }
    for (const [url, response] of this.responses) {
      if (now - response.at >= RESPONSE_TTL_MS) this.responses.delete(url);
    }
    for (const [requestId, expires] of this.redirects) {
      if (now >= expires) this.redirects.delete(requestId);
    }
  }

  observeRedirect(requestId: string): void {
    const expires = this.now() + CLICK_TTL_MS;
    const evicted = setRecent(this.redirects, MAX_ENTRIES, requestId, expires);
    // If a live marker is evicted, omit new matches until it would have expired.
    if (evicted) this.redirectsOverflowUntil = evicted[1];
  }

  rememberClick(
    tabId: number, href: string, pageUrl: string, linkText: unknown, pageTitle: unknown,
    tabUrl?: string, approved?: () => boolean,
  ): void {
    // A second click, even one without text, must not reuse the previous label.
    this.clicks.delete(tabId);
    const page = httpPage(pageUrl);
    const hints = normalizeDownloadNameHints(linkText, pageTitle);
    if (tabId < 0 || !page || !httpPage(href) || !hints) return;
    setRecent(this.clicks, MAX_ENTRIES, tabId, {
      tabId, href, page: page.href, at: this.now(), hints, tabPage: httpPage(tabUrl)?.href, approved,
    });
  }

  beginNavigation(
    requestId: string,
    tabId: number,
    href: string,
    pageUrl: string | undefined,
    sourceUrl: string | undefined,
    initiator: string | undefined,
    other = false,
  ): void {
    // Do not turn an unrelated navigation into a click match on a redirected hop.
    const now = this.now();
    if (this.requests.has(requestId) || now < this.redirectsOverflowUntil ||
        now < (this.redirects.get(requestId) ?? 0)) return;
    const click = this.clicks.get(tabId);
    if (!click || (other && click.href !== href)) return;
    this.clicks.delete(tabId);
    if (click.href !== href || now - click.at >= CLICK_TTL_MS) return;
    if (other && httpPage(href)?.origin !== httpPage(click.page)?.origin) return;
    if (sourceUrl) {
      // Firefox supplies the full initiating document URL.
      if (httpPage(sourceUrl)?.href !== click.page) return;
    } else {
      // Chrome only supplies the initiator origin. Require tab URL evidence too, falling
      // back to the browser's sender.tab snapshot before the worker restores tab state.
      const page = httpPage(pageUrl || click.tabPage);
      if (!page || page.href !== click.page || httpPage(initiator)?.origin !== page.origin) return;
    }
    setRecent(this.requests, MAX_ENTRIES, requestId, click);
  }

  takeNavigation(requestId: string, tabId: number): DownloadNameHints | undefined {
    const click = this.requests.get(requestId);
    if (!click || click.tabId !== tabId) return undefined;
    this.requests.delete(requestId);
    return this.now() - click.at < CLICK_TTL_MS && click.approved?.() !== false ? click.hints : undefined;
  }

  observeDownloadResponse(requestId: string, tabId: number, finalUrl: string): void {
    if (finalUrl.length > MAX_DOWNLOAD_HINT_URL_LENGTH) return;
    const at = this.now();
    const previous = this.responses.get(finalUrl);
    // DownloadItem has no tabId/requestId. A competing response makes the join ambiguous,
    // including responses that have no matching click; never fall back to the last tab for a URL.
    const ambiguous = (previous !== undefined && at - previous.at < RESPONSE_TTL_MS) ||
      this.evictedResponses.has(finalUrl, at);
    const evicted = setRecent(this.responses, MAX_ENTRIES, finalUrl, {
      at, requestId: ambiguous ? undefined : requestId, tabId,
    });
    if (evicted && at - evicted[1].at < RESPONSE_TTL_MS) {
      this.evictedResponses.remember(evicted[0], evicted[1].at + RESPONSE_TTL_MS);
    }
  }

  takeDownload(
    originalUrl: string,
    finalUrl: string,
    referrer: string | undefined,
    startTime: string,
    expectedRequestId?: string,
  ): DownloadNameHints | undefined {
    const response = this.responses.get(finalUrl);
    if (!response?.requestId || (expectedRequestId !== undefined && response.requestId !== expectedRequestId)) return undefined;
    const click = this.requests.get(response.requestId);
    if (!click || click.tabId !== response.tabId) return undefined;
    const now = this.now();
    if (now - response.at >= RESPONSE_TTL_MS || now - click.at >= CLICK_TTL_MS) return undefined;
    if (click.href !== originalUrl || httpPage(referrer)?.href !== click.page) return undefined;
    if (!(Date.parse(startTime) >= click.at) || click.approved?.() === false) return undefined;
    // Leave a short-lived marker so a second response cannot immediately make this URL look unique.
    this.requests.delete(response.requestId);
    return click.hints;
  }
}

export const downloadNameHints = new DownloadNameHintCapture();
