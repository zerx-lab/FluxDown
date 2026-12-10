import { describe, expect, test } from "bun:test";
import { isBodylessGet, RequestRecordCache } from "./request-record";

const FORM = "https://site.example/download";
const CDN = "https://cdn.example/file.rar?token=1";
const ID = "request-1";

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
      expect(cache.getForDownload(CDN, 2)).toBeUndefined();
      cache.record(ID, CDN, "GET", undefined, 3);
      expect(isBodylessGet(cache.getForDownload(CDN, 3))).toBe(true);
    });
  }

  for (const status of [307, 308]) {
    test(`${status} preserves the non-GET method on the target`, () => {
      const cache = postedForm();
      cache.redirect(ID, FORM, CDN, "POST", status, 2);
      cache.record(ID, CDN, "POST", undefined, 3);
      expect(cache.getForDownload(CDN, 3)?.method).toBe("POST");
    });
  }

  test("overlapping redirects keep separate methods and cannot identify a download by URL alone", () => {
    const cache = postedForm();
    cache.record("request-2", FORM, "GET", undefined, 2);
    cache.redirect(ID, FORM, CDN, "POST", 307, 3);
    cache.redirect("request-2", FORM, CDN, "GET", 308, 4);
    cache.record("request-2", CDN, "GET", undefined, 5);
    cache.record(ID, CDN, "POST", undefined, 6);
    expect(cache.getForRequest(CDN, ID)?.method).toBe("POST");
    expect(cache.getForRequest(CDN, "request-2")?.method).toBe("GET");
    expect(cache.getForDownload(CDN)).toBeNull();
  });

  test("an expired POST is not mistaken for a fresh download before the next prune", () => {
    const cache = postedForm();
    expect(cache.getForDownload(FORM, 60_002)).toBeUndefined();
  });

  test("a GET body remains non-replayable across a 307 without requestBody on the next hop", () => {
    const cache = new RequestRecordCache();
    cache.record(ID, FORM, "GET", true, 1);
    cache.redirect(ID, FORM, CDN, "GET", 307, 2);
    cache.record(ID, CDN, "GET", undefined, 3);
    expect(isBodylessGet(cache.getForRequest(CDN, ID))).toBe(false);
  });
});
