import { describe, expect, test } from "bun:test";
import { carryAcrossRedirect, recordCapturedRequest } from "./request-record";
import type { CapturedBody, RequestRecordCache } from "./request-record";

const FORM = "https://site.example/download";
const CDN = "https://cdn.example/file.rar?token=1";
const BODY: CapturedBody = { kind: "formData", fields: { id: ["42"] } };
const ID = "request-1";

function postedForm(): RequestRecordCache {
  const cache: RequestRecordCache = new Map();
  recordCapturedRequest(cache, ID, FORM, "POST", BODY, 1);
  return cache;
}

describe("request record across redirects", () => {
  for (const status of [301, 302, 303]) {
    test(`${status} turns the follow-up into GET: target carries no POST`, () => {
      const cache = postedForm();
      carryAcrossRedirect(cache, ID, FORM, CDN, status, 2);
      expect(cache.has(CDN)).toBe(false);
    });
  }

  for (const status of [307, 308]) {
    test(`${status} preserves method and body on the target`, () => {
      const cache = postedForm();
      carryAcrossRedirect(cache, ID, FORM, CDN, status, 2);
      // 下一跳浏览器不再给出 requestBody 时沿用带过来的体。
      recordCapturedRequest(cache, ID, CDN, "POST", undefined, 3);
      expect(cache.get(CDN)).toMatchObject({ method: "POST", body: BODY });
    });
  }

  test("a distinct POST without a body does not inherit the last POST to the same URL", () => {
    const cache = postedForm();
    recordCapturedRequest(cache, "request-2", FORM, "POST", undefined, 2);
    expect(cache.get(FORM)?.body).toBeUndefined();
  });

  test("a new request to the redirect target does not inherit its pending body", () => {
    const cache = postedForm();
    carryAcrossRedirect(cache, ID, FORM, CDN, 307, 2);
    recordCapturedRequest(cache, "request-2", CDN, "POST", undefined, 3);
    expect(cache.get(CDN)?.body).toBeUndefined();
  });

  test("a redirect for another request does not copy the last POST from the same URL", () => {
    const cache = postedForm();
    carryAcrossRedirect(cache, "request-2", FORM, CDN, 307, 2);
    expect(cache.has(CDN)).toBe(false);
  });

  test("a reported but unrepresentable redirect body overrides an earlier captured body", () => {
    const cache = postedForm();
    carryAcrossRedirect(cache, ID, FORM, CDN, 308, 2);
    recordCapturedRequest(cache, ID, CDN, "POST", null, 3);
    expect(cache.get(CDN)?.body).toBeNull();
  });
});
