import { describe, expect, test } from "bun:test";
import { isBodylessGet, RequestRecordCache } from "./request-record";

const FORM = "https://site.example/download";
const CDN = "https://cdn.example/file.rar?token=1";
const ID = "request-1";
const download = (url: string, time: number) => ({ url, startTime: new Date(time).toISOString(), mime: "application/zip" });

function postedForm(): RequestRecordCache {
  const cache = new RequestRecordCache();
  cache.record(ID, FORM, "POST", true, 1);
  return cache;
}

describe("request record across redirects", () => {
  for (const status of [301, 302, 303]) {
    test(`${status} turns the follow-up into GET: target carries no POST`, () => {
      const cache = postedForm();
      cache.redirect(ID, FORM, CDN, "POST", status, 2);
      expect(cache.matchDownload(download(FORM, 4), CDN, 4)).toBeUndefined();
      cache.record(ID, CDN, "GET", undefined, 3);
      cache.recordResponse(ID, CDN, "GET", 4, "application/zip", 4);
      expect(isBodylessGet(cache.matchDownload(download(FORM, 4), CDN, 4))).toBe(true);
    });
  }

  for (const status of [307, 308]) {
    test(`${status} preserves the non-GET method on the target`, () => {
      const cache = postedForm();
      cache.redirect(ID, FORM, CDN, "POST", status, 2);
      cache.record(ID, CDN, "POST", undefined, 3);
      cache.recordResponse(ID, CDN, "POST", 4, "application/zip", 4);
      expect(cache.matchDownload(download(FORM, 4), CDN, 4)?.method).toBe("POST");
    });
  }

  test("overlapping redirects keep separate methods and cannot identify a download by URL alone", () => {
    const cache = postedForm();
    cache.record("request-2", FORM, "GET", undefined, 2);
    cache.redirect(ID, FORM, CDN, "POST", 307, 3);
    cache.redirect("request-2", FORM, CDN, "GET", 308, 4);
    cache.record("request-2", CDN, "GET", undefined, 5);
    cache.record(ID, CDN, "POST", undefined, 6);
    cache.recordResponse(ID, CDN, "POST", 7, "application/zip", 7);
    cache.recordResponse("request-2", CDN, "GET", 8, "application/zip", 8);
    expect(cache.matchDownload(download(FORM, 7), CDN, 8)?.method).toBe("POST");
    expect(cache.matchDownload(download(FORM, 8), CDN, 8)).toBeUndefined();
  });

  test("an expired POST is not mistaken for a fresh download before the next prune", () => {
    const cache = postedForm();
    cache.recordResponse(ID, FORM, "POST", 2, "application/zip", 2);
    expect(cache.matchDownload(download(FORM, 3), FORM, 60_003)).toBeUndefined();
  });

  test("a GET body remains non-replayable across a 307 without requestBody on the next hop", () => {
    const cache = new RequestRecordCache();
    cache.record(ID, FORM, "GET", true, 1);
    cache.redirect(ID, FORM, CDN, "GET", 307, 2);
    cache.record(ID, CDN, "GET", undefined, 3);
    expect(isBodylessGet(cache.getForRequest(CDN, ID))).toBe(false);
  });
});

test("a page opened at the same URL is not taken for the form response that became the download", () => {
  const cache = postedForm();
  const item = download(FORM, 300);
  expect(cache.matchDownload(item, FORM, 300)).toBeUndefined();
  cache.recordResponse(ID, FORM, "POST", 2, "application/zip", 2);
  cache.record("page", FORM, "GET", undefined, 280);
  cache.recordResponse("page", FORM, "GET", 285, "text/html", 285);
  expect(cache.matchDownload(item, FORM, 300)?.requestId).toBe(ID);
  expect(cache.matchDownload({ ...item, mime: "text/html" }, FORM, 300)?.requestId).toBe("page");
});

test("a download that starts long after its response still matches, but a handed-over response only covers its copies", () => {
  const cache = new RequestRecordCache();
  cache.record(ID, CDN, "GET", undefined, 1);
  cache.recordResponse(ID, CDN, "GET", 2, "application/zip", 2);
  const late = download(CDN, 20_000);
  const request = cache.matchDownload(late, CDN, 20_000);
  expect(request?.requestId).toBe(ID);
  if (!request) return;
  request.takenOverAt = Infinity;
  expect(cache.matchDownload(late, CDN, 20_000)?.requestId).toBe(ID);
  request.takenOverAt = 100;
  expect(cache.matchDownload(late, CDN, 20_000)).toBeUndefined();
  expect(cache.matchDownload(download(CDN, 2_000), CDN, 20_000)?.requestId).toBe(ID);
});

test.each([["same", "a=1", true], ["different", "a=2", false]] as const)(
  "a double click whose second request is still pending is matched only with the same context (%s)",
  (_label, cookies, matched) => {
    const cache = new RequestRecordCache();
    const click = (id: string, sent: string, time: number) => {
      cache.record(id, CDN, "GET", undefined, time);
      cache.recordHeaders(id, CDN, "GET", { headers: {}, cookies: sent, navigationPreload: false, ts: time });
    };
    click("first", "a=1", 10);
    click("second", cookies, 150);
    cache.recordResponse("first", CDN, "GET", 200, "application/zip", 200);
    expect(cache.matchDownload(download(CDN, 201), CDN, 201)?.requestId).toBe(matched ? "first" : undefined);
  },
);

test("a sniffed MIME type and a script-redirect first URL do not hide the only candidate", () => {
  const cache = new RequestRecordCache();
  cache.record(ID, CDN, "GET", undefined, 1);
  cache.recordResponse(ID, CDN, "GET", 2, "text/plain", 2);
  expect(cache.matchDownload(download(FORM, 3), CDN, 3)?.requestId).toBe(ID);
});

test("the latest of several equal GETs is used, and a failed request no longer blocks matching", () => {
  const cache = new RequestRecordCache();
  for (const [id, time] of [["first", 10], ["second", 20]] as const) {
    cache.record(id, CDN, "GET", undefined, time);
    cache.recordResponse(id, CDN, "GET", time, "application/zip", time);
  }
  cache.record("aborted", CDN, "GET", undefined, 15);
  expect(cache.matchDownload(download(CDN, 25), CDN, 25)).toBeUndefined();
  cache.fail("aborted");
  expect(cache.matchDownload(download(CDN, 25), CDN, 25)?.requestId).toBe("second");
});

test.each(["before", "after"] as const)(
  "an unresolved same-chain request recorded %s a confirmed response makes the match ambiguous",
  (order) => {
    const cache = new RequestRecordCache();
    const competing = () => cache.record("unresolved", FORM, "GET", undefined, 280);
    if (order === "before") competing();
    cache.record("successful", FORM, "GET", undefined, 279);
    cache.recordResponse("successful", FORM, "GET", 290, "application/zip", 290);
    if (order === "after") competing();
    expect(cache.matchDownload(download(FORM, 295), FORM, 300)).toBeUndefined();
  },
);

test("unresolved requests after the item started or on another URL chain do not shadow a match", () => {
  const cache = new RequestRecordCache();
  cache.record("matching", FORM, "GET", undefined, 268);
  cache.redirect("matching", FORM, CDN, "GET", 302, 273);
  cache.record("matching", CDN, "GET", undefined, 280);
  cache.recordResponse("matching", CDN, "GET", 290, "application/zip", 290);
  cache.record("different-source", CDN, "GET", undefined, 280);
  cache.record("late", FORM, "GET", undefined, 299);
  cache.redirect("late", FORM, CDN, "GET", 302, 301);
  expect(cache.matchDownload(download(FORM, 295), CDN, 305)?.requestId).toBe("matching");

  // Its known first hop is enough to make a redirect whose response evidence
  // is missing ambiguous; don't assume it stopped at the original URL.
  cache.record("unknown-destination", FORM, "GET", undefined, 285);
  expect(cache.matchDownload(download(FORM, 295), CDN, 305)).toBeUndefined();
});
test("headers on a hop with no initial request event cannot prove a bodyless GET", () => {
  const cache = new RequestRecordCache();
  cache.recordHeaders(ID, CDN, "GET", { headers: {}, cookies: "", navigationPreload: false, ts: 2 });
  cache.recordResponse(ID, CDN, "GET", 3, "application/zip", 3);
  const request = cache.matchDownload(download(CDN, 4), CDN, 4);
  expect(request?.requestId).toBe(ID);
  expect(isBodylessGet(request)).toBe(false);
});
