import { MAX_DOWNLOAD_HINT_URL_LENGTH, normalizeDownloadNameHints } from "@/utils/download-name-hints";
import type { DownloadNameHints } from "@/utils/download-name-hints";

const CLICK_TTL_MS = 10_000;
const RESPONSE_TTL_MS = 5_000;
const MAX_ENTRIES = 64;

interface ClickHint {
  tabId: number;
  href: string;
  page: string;
  at: number;
  hints: DownloadNameHints;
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

function putRecent<K, V>(map: Map<K, V>, key: K, value: V): void {
  map.delete(key);
  if (map.size === MAX_ENTRIES) {
    const oldest = map.keys().next();
    if (!oldest.done) map.delete(oldest.value);
  }
  map.set(key, value);
}

/** In-memory join: trusted content click → browser navigation → browser download. */
export class DownloadNameHintCapture {
  private readonly clicks = new Map<number, ClickHint>();
  private readonly requests = new Map<string, ClickHint>();
  private readonly responses = new Map<string, { at: number; requestId?: string; tabId: number }>();
  private readonly redirects = new Map<string, number>();
  private redirectsOverflowUntil = 0;

  constructor(private readonly now: () => number = Date.now) {}

  clear(): void {
    this.clicks.clear();
    this.requests.clear();
    this.responses.clear();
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
    if (this.redirects.size === MAX_ENTRIES && !this.redirects.has(requestId)) {
      const oldest = this.redirects.values().next();
      // If a live marker is evicted, omit new matches until it would have expired.
      if (!oldest.done) this.redirectsOverflowUntil = oldest.value;
    }
    putRecent(this.redirects, requestId, expires);
  }

  rememberClick(tabId: number, href: string, pageUrl: string, linkText: unknown, pageTitle: unknown): void {
    // A second click, even one without text, must not reuse the previous label.
    this.clicks.delete(tabId);
    const page = httpPage(pageUrl);
    const hints = normalizeDownloadNameHints(linkText, pageTitle);
    if (tabId < 0 || !page || !httpPage(href) || !hints) return;
    putRecent(this.clicks, tabId, { tabId, href, page: page.href, at: this.now(), hints });
  }

  beginNavigation(
    requestId: string,
    tabId: number,
    href: string,
    pageUrl: string | undefined,
    sourceUrl: string | undefined,
    initiator: string | undefined,
  ): void {
    // Do not turn an unrelated navigation into a click match on a redirected hop.
    const now = this.now();
    if (this.requests.has(requestId) || now < this.redirectsOverflowUntil ||
        now < (this.redirects.get(requestId) ?? 0)) return;
    const click = this.clicks.get(tabId);
    if (!click) return;
    this.clicks.delete(tabId);
    if (click.href !== href || now - click.at >= CLICK_TTL_MS) return;
    if (sourceUrl) {
      // Firefox supplies the full initiating document URL.
      if (httpPage(sourceUrl)?.href !== click.page) return;
    } else {
      // Chrome supplies only the initiator origin. Also require the current document in this tab.
      const page = httpPage(pageUrl);
      if (!page || page.href !== click.page || httpPage(initiator)?.origin !== page.origin) return;
    }
    putRecent(this.requests, requestId, click);
  }

  takeNavigation(requestId: string, tabId: number): DownloadNameHints | undefined {
    const click = this.requests.get(requestId);
    if (!click || click.tabId !== tabId) return undefined;
    this.requests.delete(requestId);
    return this.now() - click.at < CLICK_TTL_MS ? click.hints : undefined;
  }

  observeDownloadResponse(requestId: string, tabId: number, finalUrl: string): void {
    if (finalUrl.length > MAX_DOWNLOAD_HINT_URL_LENGTH) return;
    const at = this.now();
    const previous = this.responses.get(finalUrl);
    // DownloadItem has no tabId/requestId. A competing response makes the join ambiguous,
    // including responses that have no matching click; never fall back to the last tab for a URL.
    const ambiguous = previous !== undefined && at - previous.at < RESPONSE_TTL_MS;
    putRecent(this.responses, finalUrl, { at, requestId: ambiguous ? undefined : requestId, tabId });
  }

  takeDownload(
    originalUrl: string,
    finalUrl: string,
    referrer: string | undefined,
    startTime: string,
  ): DownloadNameHints | undefined {
    const response = this.responses.get(finalUrl);
    if (!response?.requestId) return undefined;
    const click = this.requests.get(response.requestId);
    if (!click || click.tabId !== response.tabId) return undefined;
    const now = this.now();
    if (now - response.at >= RESPONSE_TTL_MS || now - click.at >= CLICK_TTL_MS) return undefined;
    if (click.href !== originalUrl || httpPage(referrer)?.href !== click.page) return undefined;
    if (!(Date.parse(startTime) >= click.at)) return undefined;
    // Leave a short-lived marker so a second response cannot immediately make this URL look unique.
    this.requests.delete(response.requestId);
    return click.hints;
  }
}

export const downloadNameHints = new DownloadNameHintCapture();
