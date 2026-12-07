import { describe, expect, test } from "bun:test";
import { RequestRecordCache } from "./request-record";
import type { CapturedBody } from "./request-record";

const FORM = "https://site.example/download";
const CDN = "https://cdn.example/file.rar?token=1";
const BODY: CapturedBody = { kind: "formData", fields: { id: ["42"] } };
const ID = "request-1";

function postedForm(): RequestRecordCache {
  const cache = new RequestRecordCache();
  cache.record(ID, FORM, "POST", BODY, 1);
  return cache;
}

describe("request record across redirects", () => {
  for (const status of [301, 302, 303]) {
    test(`${status} turns the follow-up into GET: target carries no POST`, () => {
      const cache = postedForm();
      cache.redirect(ID, FORM, CDN, "POST", status, 2);
      expect(cache.getForDownload(CDN)).toBeUndefined();
    });
  }

  for (const status of [307, 308]) {
    test(`${status} preserves method and body on the target`, () => {
      const cache = postedForm();
      cache.redirect(ID, FORM, CDN, "POST", status, 2);
      // 下一跳浏览器不再给出 requestBody 时沿用带过来的体。
      cache.record(ID, CDN, "POST", undefined, 3);
      expect(cache.getForDownload(CDN)).toMatchObject({ method: "POST", body: BODY });
    });
  }

  test("two overlapping POSTs keep their own bodies across the same 307/308 targets", () => {
    const secondBody: CapturedBody = { kind: "formData", fields: { id: ["99"] } };
    const cache = postedForm();
    cache.record("request-2", FORM, "POST", secondBody, 2);
    cache.redirect(ID, FORM, CDN, "POST", 307, 3);
    cache.redirect("request-2", FORM, CDN, "POST", 308, 4);
    cache.record("request-2", CDN, "POST", undefined, 5);
    cache.record(ID, CDN, "POST", undefined, 6);
    expect(cache.getForRequest(CDN, ID)?.body).toEqual(BODY);
    expect(cache.getForRequest(CDN, "request-2")?.body).toEqual(secondBody);
    expect(cache.getForDownload(CDN)).toBeNull();
  });

  test("a new request to the redirect target does not inherit its pending body", () => {
    const cache = postedForm();
    cache.redirect(ID, FORM, CDN, "POST", 307, 2);
    cache.record("request-2", CDN, "POST", undefined, 3);
    expect(cache.getForRequest(CDN, "request-2")?.body).toBeUndefined();
  });

  test("an observed 307 with no captured source leaves the target unsafe instead of borrowing another body", () => {
    const cache = postedForm();
    cache.redirect("request-2", FORM, CDN, "POST", 307, 2);
    cache.record("request-2", CDN, "POST", undefined, 3);
    expect(cache.getForDownload(CDN)?.body).toBeNull();
  });

  test("a reported but unrepresentable redirect body overrides an earlier captured body", () => {
    const cache = postedForm();
    cache.redirect(ID, FORM, CDN, "POST", 308, 2);
    cache.record(ID, CDN, "POST", null, 3);
    expect(cache.getForDownload(CDN)?.body).toBeNull();
  });
});
