import { describe, expect, test } from "bun:test";
import { BrowserDownloadSourceCapture } from "./browser-download-source";

const PAGE = "https://source.test/releases?version=2";
const FIRST = "https://source.test/get?id=2";
const HOP = "https://mirror.test/sign?id=abc";
const FINAL = "https://cdn.test/files/release.zip";
const event = (url: string, requestId = "download", tabId = 1) => ({ requestId, tabId, url });
const chrome = { type: "main_frame", frameId: 0, initiator: "https://source.test" };
const sourcePolicy = { origin: "https://source.test", exact: true };

function fixture() {
  let now = 20_000;
  return {
    capture: new BrowserDownloadSourceCapture(() => now),
    start: (offset = 0) => new Date(now + offset).toISOString(),
    advance: (ms: number) => { now += ms; },
  };
}

describe("browser download provenance", () => {
  test("Chromium joins the clicked page and first hop to one download without a Referer", () => {
    const { capture, start } = fixture();
    capture.rememberClick(1, `${FIRST}#link`, `${PAGE}#active`);
    capture.beginRequest({ ...event(FIRST), ...chrome }, PAGE);
    capture.observeRedirect(event(FIRST), HOP);
    capture.beginRequest({ ...event(HOP), ...chrome }, "https://source.test/other");
    capture.observeRedirect(event(HOP), FINAL);
    capture.beginRequest({ ...event(FINAL), ...chrome }, "https://source.test/other");
    capture.observeResponse(event(FINAL));

    expect(capture.takeDownload(HOP, FINAL, undefined, start())).toBeUndefined();
    expect(capture.takeDownload(FIRST, FINAL, undefined, start(-1))).toBeUndefined();
    expect(capture.takeDownload(FIRST, FINAL, undefined, start())).toEqual({ pageUrl: PAGE, firstUrl: FIRST });
    expect(capture.takeDownload(FIRST, FINAL, undefined, start())).toBeUndefined();
  });

  test("a slow redirect keeps policy evidence for a fresh response, not a later download", () => {
    const { capture, start, advance } = fixture();
    capture.beginRequest({ ...event(FIRST), ...chrome, originUrl: PAGE }, PAGE);
    advance(61_000);
    capture.pruneExpired();
    capture.observeRedirect(event(FIRST), FINAL);
    capture.observeResponse(event(FINAL), true);
    capture.finishRequest("download");
    const startedAt = start();

    expect(capture.peekDownloadPolicy(FIRST, HOP, startedAt)).toBeUndefined();
    expect(capture.peekDownloadPolicy(FIRST, FINAL, startedAt)).toEqual(sourcePolicy);
    expect(capture.peekDownloadPage(FIRST, FINAL, undefined, startedAt)).toBe(PAGE);

    advance(10_000);
    expect(capture.peekDownloadPolicy(FIRST, FINAL, startedAt)).toBeUndefined();
  });

  test("an older pending request remains ambiguous until it terminates, even across the request TTL", () => {
    const { capture, start, advance } = fixture();
    const competing = event(FINAL, "competing", 2);
    capture.beginRequest({ ...competing, ...chrome, originUrl: "https://other.test/" });
    advance(61_000);
    capture.pruneExpired();

    capture.beginRequest({ ...event(FINAL), ...chrome, originUrl: PAGE }, PAGE);
    capture.observeResponse(event(FINAL), true);
    expect(capture.peekDownloadPolicy(FINAL, FINAL, start())).toBeUndefined();

    capture.finishRequest(competing.requestId);
    advance(11_000);
    capture.pruneExpired();
    const next = event(FINAL, "next");
    capture.beginRequest({ ...next, ...chrome, originUrl: PAGE }, PAGE);
    capture.observeResponse(next, true);
    expect(capture.peekDownloadPolicy(FINAL, FINAL, start())).toEqual(sourcePolicy);
  });

  test("a navigation that fails after provenance eviction cannot block a later attachment", () => {
    const { capture, start, advance } = fixture();
    const failed = event(FINAL, "failed");
    capture.beginRequest({ ...failed, ...chrome, originUrl: PAGE }, PAGE);
    for (let i = 0; i < 256; i++) {
      capture.beginRequest({ ...event(`https://busy.test/frame/${i}`, `noise-${i}`, 2), ...chrome, type: "other" });
    }
    advance(100);
    capture.finishRequest(failed.requestId);
    advance(100);

    capture.beginRequest({ ...event(FINAL), ...chrome, originUrl: PAGE }, PAGE);
    capture.observeResponse(event(FINAL), true);
    expect(capture.peekDownloadPolicy(FINAL, FINAL, start())).toEqual(sourcePolicy);
    expect(capture.takeDownload(FINAL, FINAL, undefined, start())).toEqual({ pageUrl: PAGE });
  });

  test.each([false, true])("same-origin redirect candidates can agree without supplying provenance (second response=%s)", (responded) => {
    const { capture, start } = fixture();
    const first = event(FIRST);
    const second = event(FIRST, "second", 2);
    for (const request of [first, second]) {
      capture.beginRequest({ ...request, ...chrome, originUrl: `${PAGE}&tab=${request.tabId}` });
      capture.observeRedirect(request, FINAL);
    }
    capture.observeResponse({ ...first, url: FINAL }, true);
    if (responded) capture.observeResponse({ ...second, url: FINAL }, true);

    const startedAt = start();
    expect(capture.peekDownloadPage(FIRST, FINAL, undefined, startedAt)).toBeUndefined();
    for (let i = 0; i < 300; i++) {
      const noise = event(`https://busy.test/agreement/${i}`, `noise-${i}`, 3);
      capture.beginRequest({ ...noise, ...chrome, type: "other" });
      capture.observeResponse(noise);
    }

    expect(capture.peekDownloadPolicy(FIRST, FINAL, startedAt)).toEqual({ ...sourcePolicy, exact: false });
    expect(capture.takeDownload(FIRST, FINAL, undefined, startedAt)).toBeUndefined();
    capture.retireDownload(FIRST, FINAL, startedAt);
    expect(capture.peekDownloadPolicy(FIRST, FINAL, startedAt)).toEqual({ ...sourcePolicy, exact: false });
  });

  test.each(["https://source.test:8443/releases", undefined])(
    "a different known origin contradicts policy; an unknown origin leaves only possible exclusion (%s)",
    (originUrl) => {
      const { capture, start } = fixture();
      const second = event(FINAL, "second", 2);
      capture.beginRequest({ ...event(FINAL), ...chrome, originUrl: PAGE });
      capture.beginRequest({ ...second, ...chrome, initiator: undefined, originUrl });
      capture.observeResponse(event(FINAL), true);
      capture.observeResponse(second, true);
      expect(capture.peekDownloadPolicy(FINAL, FINAL, start())).toEqual(
        originUrl ? undefined : { ...sourcePolicy, exact: false },
      );
      expect(capture.peekDownloadPage(FINAL, FINAL, undefined, start())).toBeUndefined();
      expect(capture.takeDownload(FINAL, FINAL, undefined, start())).toBeUndefined();
    },
  );

  test("a competing non-attachment response does not erase previously retained policy evidence", () => {
    const { capture, start } = fixture();
    const second = event(FINAL, "second", 2);
    capture.beginRequest({ ...event(FINAL), ...chrome, originUrl: PAGE });
    capture.beginRequest({ ...second, ...chrome, originUrl: "https://other.test/" });
    capture.observeResponse(event(FINAL), true);
    for (let i = 0; i < 300; i++) {
      capture.beginRequest({ ...event(`https://busy.test/response/${i}`, `noise-${i}`, 3), ...chrome, type: "other" });
    }
    capture.observeResponse(second);
    expect(capture.peekDownloadPolicy(FINAL, FINAL, start())).toBeUndefined();
  });

  test("only requests that overlap the item start and match both URLs count toward agreement", () => {
    const { capture, start, advance } = fixture();
    const previous = event(FIRST, "previous", 2);
    capture.beginRequest({ ...previous, ...chrome, originUrl: "https://other.test/" });
    capture.observeRedirect(previous, FINAL);
    capture.observeResponse({ ...previous, url: FINAL }, true);
    advance(1);

    capture.beginRequest({ ...event(FIRST), ...chrome, originUrl: PAGE });
    capture.observeRedirect(event(FIRST), FINAL);
    advance(999);
    const overlappingStart = start();
    advance(1);
    const isolatedStart = start();
    capture.observeResponse(event(FINAL), true);

    const otherHop = event(HOP, "other-first-hop", 2);
    capture.beginRequest({ ...otherHop, ...chrome, originUrl: "https://other.test/" });
    capture.observeRedirect(otherHop, FINAL);
    capture.observeResponse({ ...otherHop, url: FINAL }, true);
    advance(1);
    capture.beginRequest({ ...event(FIRST, "future", 2), ...chrome, originUrl: "https://other.test/" });
    capture.observeRedirect(event(FIRST, "future", 2), FINAL);

    expect(capture.peekDownloadPolicy(FIRST, FINAL, overlappingStart)).toBeUndefined();
    expect(capture.peekDownloadPolicy(FIRST, FINAL, isolatedStart)).toEqual(sourcePolicy);
  });

  test("a response without its request start prevents agreement through response-cache pressure", () => {
    const { capture, start, advance } = fixture();
    capture.observeResponse(event(FINAL, "orphan", 2), true);
    capture.beginRequest({ ...event(FINAL), ...chrome, originUrl: PAGE });
    capture.observeResponse(event(FINAL), true);
    for (let i = 0; i < 80; i++) capture.observeResponse(event(`https://busy.test/orphan/${i}`, `noise-${i}`, 3));

    expect(capture.peekDownloadPolicy(FINAL, FINAL, start())).toBeUndefined();
    advance(1_001);
    const next = event(FINAL, "next");
    capture.beginRequest({ ...next, ...chrome, originUrl: PAGE });
    capture.observeResponse(next, true);
    expect(capture.peekDownloadPolicy(FINAL, FINAL, start())).toEqual(sourcePolicy);
  });

  test("a response from before worker startup can exclude but does not identify download provenance", () => {
    const { capture, start } = fixture();
    capture.observeResponse(event(FINAL), true, () => PAGE);

    expect(capture.peekDownloadPolicy(FIRST, FINAL, start())).toEqual({ ...sourcePolicy, exact: false });
    expect(capture.peekDownloadPolicy(FIRST, FINAL, start(1_001))).toBeUndefined();
    expect(capture.peekDownloadPage(FIRST, FINAL, PAGE, start())).toBeUndefined();
    expect(capture.takeDownload(FIRST, FINAL, PAGE, start())).toBeUndefined();
  });

  test("a response-only exclusion cannot override a competing known tab", () => {
    const { capture, start } = fixture();
    capture.observeResponse(event(FINAL, "orphan", 2), true, () => PAGE);
    capture.beginRequest({
      ...event(FINAL),
      ...chrome,
      originUrl: "https://other.test/",
    });
    capture.observeResponse(event(FINAL), true);

    expect(capture.peekDownloadPolicy(FINAL, FINAL, start())).toBeUndefined();
  });

  test("Firefox blocking uses the initiating frame and the exact redirect request id", () => {
    const { capture } = fixture();
    const frame = { type: "sub_frame", frameId: 3, originUrl: `${PAGE}#active`, documentUrl: "https://embedder.test/" };
    capture.beginRequest({ ...event(FIRST), ...frame });
    capture.observeRedirect(event(FIRST), FINAL);

    expect(capture.takeNavigation(event(FINAL, "unrelated"))).toBeUndefined();
    expect(capture.takeNavigation(event(FINAL, "download", 2))).toBeUndefined();
    expect(capture.takeNavigation(event(HOP))).toBeUndefined();
    expect(capture.takeNavigation(event(FINAL))).toEqual({ pageUrl: PAGE, firstUrl: FIRST });
  });

  test("a tab origin alone cannot verify the Referer path, and an unrelated click cannot supply it", () => {
    const { capture, start } = fixture();
    capture.rememberClick(1, "https://cdn.test/unrelated.zip", PAGE);
    capture.beginRequest({ ...event(FINAL), ...chrome }, PAGE);
    capture.observeResponse(event(FINAL));
    expect(capture.takeDownload(FINAL, FINAL, "https://source.test/different-path", start())).toBeUndefined();
  });

  test("a direct Chromium download can verify its Referer against the source tab at request start", () => {
    const { capture, start } = fixture();
    capture.beginRequest({ ...event(FINAL), ...chrome, type: "other" }, `${PAGE}#view`);
    capture.observeResponse(event(FINAL));
    expect(capture.takeDownload(FINAL, FINAL, PAGE, start())).toEqual({ pageUrl: PAGE });
  });

  test("multiple response identities for a target and a missing first request are not inferred", () => {
    const { capture, start } = fixture();
    capture.beginRequest({ ...event(FIRST), ...chrome }, PAGE);
    capture.observeRedirect(event(FIRST), FINAL);
    capture.observeResponse(event(FINAL));
    capture.observeResponse(event(FINAL, "unrelated", 2));
    expect(capture.takeDownload(FIRST, FINAL, PAGE, start())).toBeUndefined();

    capture.observeRedirect(event(HOP, "orphan"), FINAL);
    capture.beginRequest({ ...event(FINAL, "orphan"), ...chrome, originUrl: PAGE });
    expect(capture.takeNavigation(event(FINAL, "orphan"))).toBeUndefined();
  });

  test("sustained unrelated eviction preserves exact-ID provenance and unrelated download joins", () => {
    const { capture, start, advance } = fixture();
    for (let wave = 0; wave < 4; wave++) {
      for (let i = 0; i < 300; i++) {
        const noise = event(`https://busy.test/frame/${wave}/${i}`, `noise-${wave}-${i}`, 2);
        capture.beginRequest({ ...noise, ...chrome });
        capture.observeResponse(noise);
      }

      const navigation = event(FIRST, `navigation-${wave}`);
      capture.beginRequest({ ...navigation, ...chrome, originUrl: PAGE });
      capture.observeRedirect(navigation, FINAL);
      expect(capture.takeNavigation({ ...navigation, url: FINAL })).toEqual({ pageUrl: PAGE, firstUrl: FIRST });

      const download = event(`${FIRST}&wave=${wave}`, `capture-${wave}`);
      const final = { ...download, url: `${FINAL}?wave=${wave}` };
      capture.rememberClick(download.tabId, download.url, PAGE);
      capture.beginRequest({ ...download, ...chrome }, PAGE);
      capture.observeRedirect(download, final.url);
      capture.observeResponse(final);
      expect(capture.peekDownloadPage(download.url, final.url, undefined, start())).toBe(PAGE);
      expect(capture.takeDownload(download.url, final.url, undefined, start())).toEqual({ pageUrl: PAGE, firstUrl: download.url });
      advance(1_000);
    }
  });

  test("taking an attachment without exportable provenance still retires its policy match", () => {
    const { capture, start, advance } = fixture();
    const request = { ...event(FIRST), ...chrome, originUrl: PAGE };
    capture.beginRequest(request, PAGE);
    capture.observeRedirect(request, FINAL);
    capture.observeResponse({ ...request, url: FINAL }, true);
    const startedAt = start();

    for (let i = 0; i < 300; i++) {
      const noise = { ...event(`https://busy.test/frame/${i}`, `noise-${i}`, 2), ...chrome };
      capture.beginRequest(noise, "https://busy.test/");
      capture.observeResponse(noise, i < 80);
    }

    expect(capture.peekDownloadPolicy(FIRST, FINAL, startedAt)).toEqual(sourcePolicy);
    expect(capture.peekDownloadPolicy(FINAL, FINAL, startedAt)).toBeUndefined();
    expect(capture.peekDownloadPolicy(FIRST, FINAL, start(-1))).toBeUndefined();
    expect(capture.takeDownload(FIRST, FINAL, undefined, startedAt)).toBeUndefined();
    expect(capture.peekDownloadPolicy(FIRST, FINAL, startedAt)).toBeUndefined();

    advance(100);
    const next = { ...request, requestId: "next" };
    capture.beginRequest(next, PAGE);
    capture.observeRedirect(next, FINAL);
    capture.observeResponse({ ...next, url: FINAL }, true);
    expect(capture.peekDownloadPolicy(FIRST, FINAL, start())).toEqual(sourcePolicy);
    expect(capture.takeDownload(FIRST, FINAL, undefined, start())).toEqual({ pageUrl: PAGE, firstUrl: FIRST });
  });

  test.each([256, 512])("an evicted live request can hide a competing URL join but not override an exact ID (%s)", (pressure) => {
    const { capture, start, advance } = fixture();
    const hidden = event(FIRST, "hidden", 2);
    capture.beginRequest({ ...hidden, ...chrome, originUrl: "https://unrelated.test/" });
    capture.observeRedirect(hidden, FINAL);
    advance(61_000);
    capture.pruneExpired();
    for (let i = 0; i < pressure; i++) {
      capture.beginRequest({ ...event(`https://busy.test/frame/${i}`, `noise-${i}`, 2), ...chrome });
    }

    capture.beginRequest({ ...event(FIRST), ...chrome, originUrl: PAGE }, PAGE);
    capture.observeRedirect(event(FIRST), FINAL);
    capture.observeResponse(event(FINAL), true);
    expect(capture.peekDownloadPolicy(FIRST, FINAL, start())).toBeUndefined();
    expect(capture.peekDownloadPage(FIRST, FINAL, undefined, start())).toBeUndefined();
    expect(capture.takeDownload(FIRST, FINAL, undefined, start())).toBeUndefined();
    expect(capture.takeNavigation(event(FINAL))).toEqual({ pageUrl: PAGE, firstUrl: FIRST });
  });

  test("an evicted response keeps its URL ambiguous while live", () => {
    const { capture, start, advance } = fixture();
    const hidden = event(FINAL, "hidden", 2);
    capture.beginRequest({ ...hidden, ...chrome, originUrl: "https://unrelated.test/" });
    capture.observeResponse(hidden);
    for (let i = 0; i < 64; i++) {
      const noise = event(`https://busy.test/frame/${i}`, `noise-${i}`, 2);
      capture.beginRequest({ ...noise, ...chrome });
      capture.observeResponse(noise);
    }

    advance(5_000);
    capture.beginRequest({ ...event(FINAL), ...chrome, originUrl: PAGE });
    capture.observeResponse(event(FINAL));
    const startedAt = start();
    expect(capture.peekDownloadPage(FINAL, FINAL, undefined, startedAt)).toBeUndefined();

    advance(5_000);
    expect(capture.takeDownload(FINAL, FINAL, undefined, startedAt)).toEqual({ pageUrl: PAGE });
  });

  test("a repeated request ID cannot mistake an evicted redirect hop for the start", () => {
    const { capture } = fixture();
    capture.beginRequest({ ...event(FIRST), ...chrome, originUrl: PAGE });
    capture.observeRedirect(event(FIRST), HOP);
    for (let i = 0; i < 256; i++) {
      capture.beginRequest({ ...event(`https://busy.test/frame/${i}`, `noise-${i}`, 2), ...chrome });
    }

    capture.beginRequest({ ...event(HOP), ...chrome, originUrl: PAGE });
    capture.observeRedirect(event(HOP), FINAL);
    expect(capture.takeNavigation(event(FINAL))).toBeUndefined();
  });

  test("invalid or oversized source URLs stay omitted independently", () => {
    const { capture } = fixture();
    const authenticated = "https://user:password@source.test/download";
    capture.beginRequest({ ...event(authenticated), ...chrome, originUrl: PAGE });
    capture.observeRedirect(event(authenticated), FINAL);
    expect(capture.takeNavigation(event(FINAL))).toEqual({ pageUrl: PAGE });

    capture.beginRequest({ ...event(`${FIRST}#tab`, "bound"), ...chrome, originUrl: `https://source.test/${"文".repeat(1_000)}` });
    capture.observeRedirect(event(FIRST, "bound"), FINAL);
    expect(capture.takeNavigation(event(FINAL, "bound"))).toEqual({ firstUrl: FIRST });

    capture.beginRequest({ ...event(FINAL, "private"), ...chrome, originUrl: authenticated });
    expect(capture.takeNavigation(event(FINAL, "private"))).toBeUndefined();

    capture.beginRequest({ ...event(FINAL, "parent-only"), type: "sub_frame", frameId: 4, documentUrl: PAGE });
    expect(capture.takeNavigation(event(FINAL, "parent-only"))).toBeUndefined();
  });

  test("oversized request URLs match policy exactly without exporting an oversized first hop", () => {
    const { capture, start } = fixture();
    const token = "x".repeat(8_192);
    const firstUrl = `${FIRST}&token=${token}`;
    const finalUrl = `${FINAL}?token=${token}`;
    const request = { ...event(firstUrl), ...chrome, originUrl: PAGE };
    capture.beginRequest(request, PAGE);
    capture.observeRedirect(request, finalUrl);
    capture.observeResponse({ ...request, url: finalUrl }, true);

    const startedAt = start();
    expect(capture.peekDownloadPolicy(`${firstUrl}a`, finalUrl, startedAt)).toBeUndefined();
    expect(capture.peekDownloadPolicy(firstUrl, `${finalUrl}a`, startedAt)).toBeUndefined();
    expect(capture.peekDownloadPolicy(firstUrl, finalUrl, startedAt)).toEqual(sourcePolicy);
    expect(capture.takeDownload(firstUrl, finalUrl, undefined, startedAt)).toEqual({ pageUrl: PAGE });
    expect(capture.peekDownloadPolicy(firstUrl, finalUrl, startedAt)).toBeUndefined();
  });

  test("a later DownloadItem cannot reuse a stale response", () => {
    const { capture, advance, start } = fixture();
    capture.beginRequest({ ...event(FINAL), ...chrome, originUrl: PAGE });
    capture.observeResponse(event(FINAL));
    advance(2_000);
    expect(capture.takeDownload(FINAL, FINAL, PAGE, start())).toBeUndefined();
    expect(capture.takeDownload(FINAL, FINAL, PAGE, start(-2_000))).toEqual({ pageUrl: PAGE });
  });
});
