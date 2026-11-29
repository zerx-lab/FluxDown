import { describe, expect, test } from "bun:test";
import { carryAcrossRedirect, consumeRequestRecord, matchDownloadRequest, recordCapturedRequest } from "./request-record";
import type { CapturedBody, RequestRecordCache } from "./request-record";

const FORM = "https://site.example/download";
const CDN = "https://cdn.example/file.rar?token=1";
const BODY: CapturedBody = { kind: "formData", fields: { id: ["42"] } };
const SECOND_FORM = "https://site.example/download/alternate";
const SECOND_BODY: CapturedBody = { kind: "formData", fields: { id: ["63"] } };

function postedForm(): RequestRecordCache {
  const cache: RequestRecordCache = new Map();
  recordCapturedRequest(cache, "post", FORM, "POST", BODY, 1);
  return cache;
}

describe("request record across redirects", () => {
  for (const status of [301, 302, 303]) {
    test(`${status} turns the follow-up into GET: target carries no POST`, () => {
      const cache = postedForm();
      carryAcrossRedirect(cache, "post", FORM, CDN, status, 2);
      expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 2)).toMatchObject({
        requestId: "post", method: "GET", body: undefined,
      });
      recordCapturedRequest(cache, "post", CDN, "GET", undefined, 3);
      expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 3)).toMatchObject({
        method: "GET", body: undefined,
      });
    });
  }

  for (const status of [307, 308]) {
    test(`${status} preserves method and body on the target`, () => {
      const cache = postedForm();
      carryAcrossRedirect(cache, "post", FORM, CDN, status, 2);
      // 下一跳浏览器不再给出 requestBody 时沿用带过来的体。
      recordCapturedRequest(cache, "post", CDN, "POST", undefined, 3);
      expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 3)).toMatchObject({
        requestId: "post", method: "POST", body: BODY,
      });
    });
  }

  test("a direct POST download replays its own transaction", () => {
    expect(matchDownloadRequest(postedForm(), { url: FORM }, 1)).toMatchObject({
      requestId: "post", method: "POST", body: BODY,
    });
  });

  test("a different method on the same URL does not inherit the old body", () => {
    const cache = postedForm();
    recordCapturedRequest(cache, "post", FORM, "PUT", undefined, 2);
    expect(matchDownloadRequest(cache, { url: FORM }, 2)).toMatchObject({
      method: "PUT", body: undefined,
    });
  });

  test("converging redirects retain both bodies and match the observable first URL", () => {
    const cache = postedForm();
    recordCapturedRequest(cache, "other", SECOND_FORM, "POST", SECOND_BODY, 1);
    carryAcrossRedirect(cache, "post", FORM, CDN, 307, 2);
    carryAcrossRedirect(cache, "other", SECOND_FORM, CDN, 308, 3);
    recordCapturedRequest(cache, "post", CDN, "POST", undefined, 4);
    recordCapturedRequest(cache, "other", CDN, "POST", undefined, 5);
    expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 5)).toMatchObject({
      requestId: "post", body: BODY,
    });
    expect(matchDownloadRequest(cache, { url: CDN, firstUrl: SECOND_FORM }, 5)).toMatchObject({
      requestId: "other", body: SECOND_BODY,
    });
    expect(matchDownloadRequest(cache, { url: CDN }, 5)).toBe(false);
    expect(matchDownloadRequest(cache, { url: CDN, firstUrl: CDN }, 5)).toBeUndefined();
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM, finalUrlUnknown: true }, 5)).toBe(false);
  });

  test("GET sharing the same observed URLs does not erase the POST or resolve the ambiguity", () => {
    const cache = postedForm();
    const post = cache.get("post")!;
    consumeRequestRecord(cache, post);
    recordCapturedRequest(cache, "get", FORM, "GET", undefined, 2);
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 2)).toBe(false);
    expect(matchDownloadRequest(cache, { url: FORM, requestId: "post", method: "POST" }, 2)).toMatchObject({
      consumed: true, method: "POST", body: BODY,
    });
    expect(matchDownloadRequest(cache, { url: FORM, requestId: "get", method: "GET" }, 2)).toMatchObject({
      method: "GET", body: undefined,
    });
  });

  test("an unavailable body does not become an empty POST after a retaining redirect", () => {
    const cache: RequestRecordCache = new Map();
    recordCapturedRequest(cache, "post", FORM, "POST", undefined, 1, true);
    carryAcrossRedirect(cache, "post", FORM, CDN, 307, 2);
    recordCapturedRequest(cache, "post", CDN, "POST", undefined, 3);
    expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 3)).toBe(false);
  });
});
