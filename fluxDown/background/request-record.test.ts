import { describe, expect, test } from "bun:test";
import {
  carryAcrossRedirect,
  completeRequest,
  consumeRequestRecord,
  isNoContentWithoutDisposition,
  matchDownloadRequest,
  MAX_GET_REQUEST_RECORDS,
  MAX_LOST_REQUEST_RECORDS,
  MAX_REPLAY_REQUEST_RECORDS,
  observeRequestHop,
  recordCapturedRequest,
  REQUEST_RECORD_TTL_MS,
  RequestRecordCache,
} from "./request-record";
import type { CapturedBody } from "./request-record";

const FORM = "https://site.example/download";
const CDN = "https://cdn.example/file.rar?token=1";
const BODY: CapturedBody = { kind: "formData", fields: { id: ["42"] } };
const SECOND_FORM = "https://site.example/download/alternate";
const SECOND_BODY: CapturedBody = { kind: "formData", fields: { id: ["63"] } };

function postedForm(): RequestRecordCache {
  const cache = new RequestRecordCache();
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
    const cache = new RequestRecordCache();
    recordCapturedRequest(cache, "post", FORM, "POST", undefined, 1, true);
    carryAcrossRedirect(cache, "post", FORM, CDN, 307, 2);
    recordCapturedRequest(cache, "post", CDN, "POST", undefined, 3);
    expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 3)).toBe(false);
  });
});

const htmlCompletion = {
  requestId: "post",
  url: FORM,
  method: "POST",
  type: "main_frame",
  statusCode: 200,
  responseHeaders: [{ name: "Content-Type", value: "Text/HTML; charset=UTF-8" }],
};

function fillCache(cache: RequestRecordCache, method: "GET" | "POST", count: number): void {
  for (let i = 0; i < count; i++) {
    recordCapturedRequest(cache, `${method}-${i}`, `https://other.example/${i}`, method,
      method === "POST" ? BODY : undefined, 2);
  }
}

describe("request record lifecycle", () => {
  test("GET churn does not take the POST body out of the replay partition", () => {
    const cache = postedForm();
    fillCache(cache, "GET", 2 * MAX_GET_REQUEST_RECORDS);
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 2)).toMatchObject({
      requestId: "post", method: "POST", body: BODY,
    });
  });

  test("an evicted competing GET still prevents guessing that the item belongs to a POST", () => {
    const cache = postedForm();
    recordCapturedRequest(cache, "get", FORM, "GET", undefined, 1);
    fillCache(cache, "GET", MAX_GET_REQUEST_RECORDS);
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 2)).toBe(false);
    expect(matchDownloadRequest(cache, { url: FORM, requestId: "post", method: "POST" }, 2))
      .toMatchObject({ body: BODY });
  });

  test("an evicted POST never becomes GET, even if a GET record survives", () => {
    const cache = postedForm();
    recordCapturedRequest(cache, "get", FORM, "GET", undefined, 1);
    fillCache(cache, "POST", MAX_REPLAY_REQUEST_RECORDS);
    const evicted = cache.get("post");
    expect(evicted?.bodyUnavailable).toBe(true);
    expect(evicted?.body).toBeUndefined();
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 2)).toBe(false);
    carryAcrossRedirect(cache, "post", FORM, CDN, 307, 3, "POST");
    recordCapturedRequest(cache, "post", CDN, "POST", undefined, 4);
    expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 4)).toBe(false);
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM, finalUrlUnknown: true }, 4)).toBe(false);
  });

  test("a newly captured redirect body replaces an evicted POST snapshot", () => {
    const cache = postedForm();
    fillCache(cache, "POST", MAX_REPLAY_REQUEST_RECORDS);
    carryAcrossRedirect(cache, "post", FORM, CDN, 308, 3, "POST");
    expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 3)).toBe(false);
    const replacement = { kind: "formData" as const, fields: { token: ["new"] } };
    recordCapturedRequest(cache, "post", CDN, "POST", replacement, 4);
    expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 4)).toMatchObject({
      requestId: "post", method: "POST", body: replacement,
    });
  });

  test("overflow of the bounded loss evidence still fails open to the browser", () => {
    const cache = postedForm();
    fillCache(cache, "POST", MAX_REPLAY_REQUEST_RECORDS + MAX_LOST_REQUEST_RECORDS);
    expect(cache.get("post")).toBeUndefined();
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 2)).toBe(false);
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 2 + REQUEST_RECORD_TTL_MS)).toBeUndefined();
  });

  test("a late download can still be unsafe after its replay bytes expire", () => {
    const cache = postedForm();
    const now = REQUEST_RECORD_TTL_MS + 2;
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, now)).toBe(false);
    expect(cache.get("post")?.body).toBeUndefined();
    observeRequestHop(cache, "post", FORM, "POST", now + REQUEST_RECORD_TTL_MS);
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, now + REQUEST_RECORD_TTL_MS)).toBe(false);
  });

  test("a late expired GET still prevents reusing a consumed POST download", () => {
    const cache = new RequestRecordCache();
    recordCapturedRequest(cache, "get", FORM, "GET", undefined, 1);
    const now = REQUEST_RECORD_TTL_MS + 2;
    cache.prune(now);
    recordCapturedRequest(cache, "post", FORM, "POST", BODY, now);
    consumeRequestRecord(cache, cache.get("post")!);
    observeRequestHop(cache, "get", FORM, "GET", now + 1);
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, now + 1)).toBe(false);
    cache.delete("post");
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, now + 1)).toMatchObject({
      requestId: "get", method: "GET", firstUrl: undefined,
    });
  });

  test("a completed ordinary POST navigation allows the real GET through", () => {
    const cache = postedForm();
    recordCapturedRequest(cache, "get", FORM, "GET", undefined, 2);
    observeRequestHop(cache, "post", FORM, "POST", 3); // 收到响应头还不能证明请求已经完成。
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 3)).toBe(false);
    completeRequest(cache, htmlCompletion, 4);
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 4)).toMatchObject({
      requestId: "get", method: "GET",
    });
  });

  test("a 204 POST with a content type does not block a same-URL GET download", () => {
    const cache = postedForm();
    recordCapturedRequest(cache, "get", FORM, "GET", undefined, 2);
    completeRequest(cache, {
      ...htmlCompletion,
      statusCode: 204,
      responseHeaders: [{ name: "Content-Type", value: "application/octet-stream" }],
    }, 3);
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 3)).toMatchObject({
      requestId: "get", method: "GET",
    });
  });

  test("download sniffing ignores a 204 MIME/size hint but not a real download's headers", () => {
    const headers = [
      { name: "Content-Type", value: "application/octet-stream" },
      { name: "Content-Length", value: "0" },
    ];
    expect(isNoContentWithoutDisposition(204, headers)).toBe(true);
    expect(isNoContentWithoutDisposition(200, headers)).toBe(false);
    expect(isNoContentWithoutDisposition(204, [
      ...headers, { name: "cOnTeNt-DisPoSiTiOn", value: "attachment" },
    ])).toBe(false);
  });

  test("a completed ordinary GET navigation does not block a later POST download", () => {
    const cache = new RequestRecordCache();
    recordCapturedRequest(cache, "get", FORM, "GET", undefined, 1);
    completeRequest(cache, { ...htmlCompletion, requestId: "get", method: "GET" }, REQUEST_RECORD_TTL_MS + 2);
    recordCapturedRequest(cache, "post", FORM, "POST", BODY, REQUEST_RECORD_TTL_MS + 3);
    expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, REQUEST_RECORD_TTL_MS + 3))
      .toMatchObject({ requestId: "post", method: "POST", body: BODY });
  });

  test("a proven non-download completion also removes an evicted POST's loss evidence", () => {
    const cache = postedForm();
    fillCache(cache, "POST", MAX_REPLAY_REQUEST_RECORDS);
    completeRequest(cache, { ...htmlCompletion, statusCode: 204, responseHeaders: [] }, 3);
    expect(matchDownloadRequest(cache, { url: FORM }, 3)).toBeUndefined();
  });

  for (const [name, completion] of [
    ["attachment even with HTML MIME", { responseHeaders: [
      ...htmlCompletion.responseHeaders, { name: "Content-Disposition", value: "attachment" },
    ] }],
    ["204 with an attachment", { statusCode: 204, responseHeaders: [
      { name: "Content-Disposition", value: "attachment" },
    ] }],
    ["binary response", { responseHeaders: [{ name: "Content-Type", value: "application/octet-stream" }] }],
    ["unobservable headers", { responseHeaders: undefined }],
    ["duplicate content types", { responseHeaders: [
      ...htmlCompletion.responseHeaders, { name: "Content-Type", value: "application/octet-stream" },
    ] }],
    ["unknown disposition", { responseHeaders: [
      ...htmlCompletion.responseHeaders, { name: "Content-Disposition", value: "x-custom" },
    ] }],
    ["non-navigation", { type: "other" }],
    ["redirect response", { statusCode: 307 }],
  ] as const) {
    test(`completion does not retire a POST with ${name}`, () => {
      const cache = postedForm();
      completeRequest(cache, { ...htmlCompletion, ...completion }, 2);
      expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 2)).toMatchObject({ body: BODY });
      recordCapturedRequest(cache, "get", FORM, "GET", undefined, 3);
      expect(matchDownloadRequest(cache, { url: FORM, firstUrl: FORM }, 3)).toBe(false);
    });
  }

  test("completion from the wrong hop and an error on the active hop cannot rule out a download", () => {
    const cache = postedForm();
    carryAcrossRedirect(cache, "post", FORM, CDN, 308, 2);
    completeRequest(cache, htmlCompletion, 3);
    observeRequestHop(cache, "post", CDN, "POST", 4); // onErrorOccurred 不会退役事务记录。
    expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 4)).toMatchObject({ body: BODY });
  });

  test("observed POST at a later hop without a saved body remains unsafe for either browser", () => {
    const cache = new RequestRecordCache();
    carryAcrossRedirect(cache, "post", FORM, CDN, 308, 2, "POST");
    recordCapturedRequest(cache, "post", CDN, "POST", undefined, 3);
    expect(matchDownloadRequest(cache, { url: CDN, firstUrl: FORM }, 3)).toBe(false);
    expect(matchDownloadRequest(cache, { url: CDN, requestId: "post", method: "POST" }, 3)).toBe(false);
    observeRequestHop(cache, "orphan", SECOND_FORM, "POST", 3);
    expect(matchDownloadRequest(cache, { url: SECOND_FORM, firstUrl: FORM }, 3)).toBe(false);
  });
});
