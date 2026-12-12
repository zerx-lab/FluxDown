import { afterEach, beforeEach, describe, expect, mock, test, vi } from "bun:test";
import { createStorageArea } from "@/utils/storage-mock.test-util";
import type { ApiResponse, BatchDownloadItem, DownloadRequest } from "@/utils/native-messaging";
import type { Browser } from "wxt/browser";

const local = createStorageArea();
const sync = createStorageArea();
let readCookies: (scope: { url: string; storeId?: string }) => Promise<Array<{ name: string; value: string }>>;
let beforeRequest: (details: Browser.webRequest.OnBeforeRequestDetails) => void;
let beforeRedirect: (details: Browser.webRequest.OnBeforeRedirectDetails) => void;
let sentHeaders: (details: Browser.webRequest.OnSendHeadersDetails) => void;
const browserDownload = mock(async (_options: { url: string }) => 1);
const probeAppReachable = mock(async () => true);
mock.module("wxt/browser", () => ({
  browser: {
    storage: { local, sync },
    runtime: { getPlatformInfo: async () => ({ os: "linux" }) },
    cookies: {
      getAll: (scope: { url: string; storeId?: string }) => readCookies(scope),
      getAllCookieStores: async () => [
        { id: "first", tabIds: [11] },
        { id: "second", tabIds: [22] },
      ],
    },
    webRequest: {
      onBeforeRequest: { addListener: (listener: typeof beforeRequest) => { beforeRequest = listener; } },
      onBeforeRedirect: { addListener: (listener: typeof beforeRedirect) => { beforeRedirect = listener; } },
      onSendHeaders: { addListener: (listener: typeof sentHeaders) => { sentHeaders = listener; } },
    },
    alarms: { get: async () => undefined, create: async () => {}, clear: async () => {} },
    downloads: { download: browserDownload },
  },
}));

// 显式列出 download-dispatch 的全部导出：bun 的 mock.module 进程内共享，其它测试文件
// （host-page-scripts.test.ts）也会替换它，所以不能依赖「真实模块」的导出。
const dispatched: DownloadRequest[] = [];
const batches: BatchDownloadItem[][] = [];
let dispatchResponse: ApiResponse | undefined;
mock.module("@/utils/download-dispatch", () => ({
  checkFluxDownAvailable: async () => true,
  checkFluxDownAvailableWithRetry: async () => true,
  checkRemoteAvailable: async () => false,
  effectiveRemoteMode: async () => "off",
  isUnreachableFailure: () => false,
  sendBatchDownloadRequest: async (items: BatchDownloadItem[]) => {
    batches.push(items);
    return { success: true, channel: "local" };
  },
  warmupNativeHost: () => {},
  sendDownloadRequest: async (request: DownloadRequest) => {
    dispatched.push(request);
    return dispatchResponse ?? { success: true, channel: "local" };
  },
}));
// breaker / tasks 只在发送成败后做熔断与轮询登记，与去重接线无关；mock 掉可避免把
// native-messaging 等被其它测试文件局部 mock 的模块拉进链接图。
mock.module("./breaker", () => ({
  allowBypass: () => {},
  claimAppDownNotice: () => true,
  markAppDown: () => {},
  markAppUp: () => {},
  probeAppReachable,
}));
mock.module("./tasks", () => ({ maybeArmTaskPollForChannel: () => {} }));

// 必须先 mock 再加载被测模块（与 host-page-scripts.test.ts 同一约定），故此处动态导入。
const { browserReplayContext, canUseLegacyProtocol, fallbackAfterSendFailure, sendToFluxDown } = await import("./sender");
const { t } = await import("@/utils/i18n");
const { captureRequest, extractAuthFromCache, installRequestCache, matchInterceptRequest } = await import("./request-cache");
const { downloadManualUrls } = await import("./downloads");
const { ingestResources } = await import("./tab-state");

vi.useFakeTimers();
installRequestCache();
vi.useRealTimers();

// 去重状态是模块级的（3s 窗口），每个用例用独立 URL 隔离。
let seq = 0;
let url = "";
const form = (id: string) => ({ kind: "formData" as const, fields: { id: [id] } });
const observePost = (requestId: string, id: string, target = url) =>
  beforeRequest({ requestId, url: target, method: "POST", requestBody: { formData: form(id).fields } } as Browser.webRequest.OnBeforeRequestDetails);
const observeHeaders = (
  requestId: string, target: string, headers: Record<string, string>, tabId = 11, method = "GET",
) => sentHeaders({
  requestId, url: target, tabId, method, type: "main_frame",
  requestHeaders: Object.entries(headers).map(([name, value]) => ({ name, value })),
} as Browser.webRequest.OnSendHeadersDetails);
const post = (id: string) => {
  const requestId = `${url}:${id}`;
  observePost(requestId, id);
  return captureRequest(requestId, url);
};

beforeEach(() => {
  url = `https://oa.example.com/api/export?case=${(seq += 1)}`;
  dispatched.length = 0;
  batches.length = 0;
  dispatchResponse = undefined;
  readCookies = async () => [];
  browserDownload.mockClear();
  probeAppReachable.mockClear();
});

afterEach(() => vi.useRealTimers());

test("a real request referrer and UA are never inferred synthetic", () => {
  const referrer = "https://oa.example.com/page";
  const actual = browserReplayContext(url, referrer, { "user-agent": "site UA" });
  expect(actual).toEqual({ referrer, headers: { "user-agent": "site UA" }, routingHints: undefined });

  const synthetic = browserReplayContext(url, referrer, {}, true);
  expect(synthetic).toEqual({
    referrer,
    headers: { "User-Agent": navigator.userAgent },
    routingHints: { pageReferrer: true, fallbackUserAgent: true },
  });
});

test("an unconfirmed single dispatch remains acknowledged but carries a warning", async () => {
  dispatchResponse = { success: true, channel: "local", data: { uncertainCount: 1 } };
  const outcome = await sendToFluxDown({ url, origin: "intercept" });
  expect(outcome.success).toBe(true);
  expect(outcome.warning).toBe(t("notify.deliveryReport", { failed: "0", uncertain: "1" }));
  expect(dispatched.map((request) => request.url)).toEqual([url]);
});

test("a deferred dispatch asks for confirmation instead of claiming it was sent to the device", async () => {
  dispatchResponse = { success: true, channel: "local", data: { pendingCount: 1 } };
  const outcome = await sendToFluxDown({ url, origin: "intercept" });
  expect(outcome.warning).toBe(t("notify.deliveryPending", { count: "1" }));
});

test("an uncertain NMH write is neither replayed nor treated as a successful handoff", async () => {
  vi.useFakeTimers();
  dispatchResponse = { success: false, channel: "local", message: "timeout", delivery: "uncertain" };
  const first = await sendToFluxDown({ url, origin: "intercept" });
  await fallbackAfterSendFailure(url, first);

  vi.advanceTimersByTime(1_000);
  const duplicate = await sendToFluxDown({ url, origin: "intercept" });
  await fallbackAfterSendFailure(url, duplicate);
  expect(first).toMatchObject({ success: false, delivery: "uncertain" });
  expect(dispatched).toHaveLength(1);
  expect(probeAppReachable).not.toHaveBeenCalled();
  expect(browserDownload).not.toHaveBeenCalled();
});

test("a live App cannot prevent browser fallback when NMH proved it did not write", async () => {
  dispatchResponse = { success: false, channel: "local", message: "postMessage failed", delivery: "not_delivered" };
  const outcome = await sendToFluxDown({ url, origin: "intercept" });
  await fallbackAfterSendFailure(url, outcome);
  expect(browserDownload).toHaveBeenCalledWith({ url });
});

describe("sendToFluxDown 自动拦截去重接线", () => {
  test("同 URL 的两次 GET 自动拦截只送达一次", async () => {
    const [a, b] = await Promise.all([
      sendToFluxDown({ url, origin: "intercept" }),
      sendToFluxDown({ url, origin: "intercept" }),
    ]);
    expect(dispatched).toHaveLength(1);
    expect(a.success && b.success).toBe(true);
  });

  test("同 URL、不同 POST body 的两次自动拦截都要送达（不得静默丢弃第二个）", async () => {
    await sendToFluxDown({ url, origin: "intercept", capture: post("1") });
    const second = await sendToFluxDown({ url, origin: "intercept", capture: post("2") });
    expect(second.success).toBe(true);
    expect(dispatched.map((r) => r.method)).toEqual(["POST", "POST"]);
    expect(dispatched.map((r) => r.body)).toEqual([form("1"), form("2")]);
  });

  test("同 URL、同 POST body 的重复自动拦截仍只送达一次", async () => {
    await sendToFluxDown({ url, origin: "intercept", capture: post("1") });
    await sendToFluxDown({ url, origin: "intercept", capture: post("1") });
    expect(dispatched).toHaveLength(1);
  });

  test("同 URL 的 GET 与 POST 互不去重", async () => {
    await sendToFluxDown({ url, origin: "intercept" });
    await sendToFluxDown({ url, origin: "intercept", capture: post("1") });
    expect(dispatched.map((r) => r.method)).toEqual([undefined, "POST"]);
  });

  test("手动发送与带 channel 的发送不去重", async () => {
    await sendToFluxDown({ url });
    await sendToFluxDown({ url });
    await sendToFluxDown({ url, origin: "intercept", channel: "local" });
    await sendToFluxDown({ url, origin: "intercept", channel: "local" });
    expect(dispatched).toHaveLength(4);
  });
});

test("request header cache prefers the exact URL and restricts cross-origin fallback", async () => {
  const cacheHeaders = (requestId: string, key: string, token: string) =>
    observeHeaders(requestId, key, {
      Authorization: `Bearer ${token}`,
      Cookie: `session=${token}`,
      "Proxy-Authorization": `Basic ${token}`,
      "X-Session": token,
      Referer: `https://oa.example.com/${token}`,
      Origin: "https://oa.example.com",
      "aCcEpT": `application/${token}`,
      "Accept-Language": "en",
      "Sec-Fetch-Mode": "navigate",
      "Sec-Fetch-Custom": token,
    });
  const sameOrigin = "https://oa.example.com:443/start";
  const otherOrigin = "https://oa.example.com:8443/start";
  cacheHeaders("same", sameOrigin, "same");
  cacheHeaders("other", otherOrigin, "other");

  await sendToFluxDown({ url, capture: captureRequest("other", url, otherOrigin) });
  await sendToFluxDown({ url, capture: captureRequest("same", url, sameOrigin) });
  cacheHeaders("same", url, "final");
  await sendToFluxDown({ url, capture: captureRequest("same", url, sameOrigin) });

  expect(dispatched[0].cookies).toBe("");
  expect(dispatched[0].headers).toEqual({
    aCcEpT: "application/other",
    "Accept-Language": "en",
    "Sec-Fetch-Mode": "navigate",
    "User-Agent": navigator.userAgent,
  });
  expect(dispatched[1].cookies).toBe("session=same");
  expect(dispatched[1].headers?.Authorization).toBe("Bearer same");
  expect(dispatched[1].headers?.["X-Session"]).toBe("same");
  expect(dispatched[2].cookies).toBe("session=final");
  expect(dispatched[2].headers?.Authorization).toBe("Bearer final");
  expect(dispatched[2].headers?.aCcEpT).toBe("application/final");
});

test.each([
  [307, "同源"],
  [307, "跨源"],
  [308, "同源"],
  [308, "跨源"],
] as const)("%i %s回放保留终点 POST 正文并按源回退请求头", async (status, scope) => {
  const sameOrigin = scope === "同源";
  const source = sameOrigin ? new URL("/start", url).href : "https://source.example/start";
  const body = form("redirected");
  const requestId = `${url}:redirect`;
  const allowedHeaders = { Accept: "application/pdf", "Sec-Fetch-Mode": "navigate" };
  const authHeaders = { Authorization: "Bearer first", "X-Session": "first" };
  observePost(requestId, "redirected", source);
  beforeRedirect({ requestId, url: source, redirectUrl: url, statusCode: status } as Browser.webRequest.OnBeforeRedirectDetails);
  observeHeaders(requestId, source, { ...allowedHeaders, ...authHeaders, Cookie: "session=first" });

  await sendToFluxDown({ url, capture: captureRequest(requestId, url, source), origin: "intercept" });

  expect(dispatched[0]).toMatchObject({
    url,
    method: "POST",
    body,
    cookies: sameOrigin ? "session=first" : "",
  });
  expect(dispatched[0].headers).toEqual({
    ...allowedHeaders,
    ...(sameOrigin ? authHeaders : {}),
    "User-Agent": navigator.userAgent,
  });
});

test("an empty exact header capture wins, and an invalid or non-HTTP(S) hop cannot supply fallback", () => {
  const source = new URL("/start", url).href;
  const requestId = `${url}:empty`;
  const headers = { Accept: "application/octet-stream" };
  const missing = { cookies: undefined, headers: undefined };
  observeHeaders(requestId, source, headers);
  expect(extractAuthFromCache(requestId, url, source)).toEqual({ cookies: "", headers });
  expect(extractAuthFromCache(requestId, `blob:${url}`, source)).toEqual(missing);
  for (const unsupported of [`blob:${url}`, "not-a-url"]) {
    observeHeaders(requestId, unsupported, headers);
    expect(extractAuthFromCache(requestId, url, unsupported)).toEqual(missing);
  }
  observeHeaders(requestId, url, {});
  expect(extractAuthFromCache(requestId, url, source)).toEqual({ cookies: "", headers: undefined });
});

test("manual single and batch URLs only use matching resources from the source tab", async () => {
  const first = `${url}:first`;
  const second = `${url}:second`;
  const tabTwoPage = "https://oa.example.com/second-page";
  const selectingPage = "https://oa.example.com/first-page";
  const otherHeaders = { aUtHoRiZaTiOn: "Bearer other", cOoKiE: "session=other", rEfErEr: tabTwoPage };
  observePost(second, "other-tab-post");
  observeHeaders(first, url, { Authorization: "Bearer local", Cookie: "session=local", Referer: selectingPage });
  observeHeaders(second, url, otherHeaders, 22, "POST");

  const firstAuth = extractAuthFromCache(first, url);
  ingestResources(11, selectingPage, [{ url, type: "document", detectedBy: "webRequest", isAttachment: true }], firstAuth);
  ingestResources(22, tabTwoPage, [{ url, type: "document", detectedBy: "webRequest", isAttachment: true }], extractAuthFromCache(second, url));
  const queried: Array<{ url: string; storeId?: string }> = [];
  readCookies = async (scope) => {
    queried.push(scope);
    return scope.storeId === "first" ? [{ name: "store", value: "local" }] : [];
  };

  await downloadManualUrls([url], selectingPage, 11);
  const unrelated = new URL("/public.zip", url).href;
  await downloadManualUrls([url, unrelated], selectingPage, 11);
  await downloadManualUrls([url], undefined, undefined);
  for (const request of [dispatched[0], batches[0][0]]) {
    expect(request.cookies).toBe("session=local");
    expect(request.headers?.Authorization).toBe("Bearer local");
    expect(request.method).toBeUndefined();
    expect(request.body).toBeUndefined();
  }
  expect(batches[0][1].cookies).toBe("store=local");
  expect(dispatched[1].cookies).toBe("");
  expect(dispatched[1].headers).toEqual({ "User-Agent": navigator.userAgent });
  expect(queried).toEqual([{ url: unrelated, storeId: "first" }, { url }]);

  const capture = matchInterceptRequest(url, undefined, tabTwoPage);
  expect(capture).toMatchObject({
    tabId: 22, method: "POST", body: form("other-tab-post"),
    cookies: "session=other", headers: { aUtHoRiZaTiOn: "Bearer other" },
  });
  expect(matchInterceptRequest(url, undefined, undefined)).toBeUndefined();
  observeHeaders(`${url}:third`, url, otherHeaders, 33);
  expect(matchInterceptRequest(url, undefined, tabTwoPage)).toBeUndefined();
});

test("an interception without a source never borrows the default cookie store", async () => {
  readCookies = async () => [{ name: "defaultSession", value: "other" }];
  await sendToFluxDown({ url, origin: "intercept" });
  expect(dispatched[0]).toMatchObject({ cookies: "", routingHints: { contextUnknown: true } });
});

test("a cookie store match does not certify an uncorrelated interception", async () => {
  readCookies = async () => [];
  await sendToFluxDown({ url, tabId: 11, origin: "intercept" });
  expect(dispatched[0]).toMatchObject({ cookies: "", routingHints: { contextUnknown: true } });
});

test("URL-only handoff cannot discard real headers, a POST or a probe-skip hint", () => {
  const publicRequest = { url, ...browserReplayContext(url, "https://oa.example.com/page", {}, true) };
  expect(canUseLegacyProtocol(publicRequest)).toBe(true);
  expect(canUseLegacyProtocol({ ...publicRequest, cookies: "session=local" })).toBe(false);
  expect(canUseLegacyProtocol({ ...publicRequest, method: "POST", body: form("request") })).toBe(false);
  expect(canUseLegacyProtocol({ ...publicRequest, headers: { ...publicRequest.headers, Authorization: "example" } })).toBe(false);
  expect(canUseLegacyProtocol({ ...publicRequest, fileSize: -1 })).toBe(false);
});

test("cookie rejection marks unknown context without dropping available replay metadata", async () => {
  readCookies = async () => { throw new Error("cookie permission denied"); };
  const referrer = "https://oa.example.com/page";
  await sendToFluxDown({
    url, referrer, pageReferrer: true, filename: "report.zip", tabId: 11,
    storedHeaders: { "Accept-Language": "en", "user-agent": "site UA" },
  });
  expect(dispatched[0]).toMatchObject({
    url, referrer, filename: "report.zip", cookies: "",
    headers: { "Accept-Language": "en", "user-agent": "site UA" },
    routingHints: { contextUnknown: true, pageReferrer: true, fallbackUserAgent: false },
  });
  await sendToFluxDown({ url, tabId: 11, storedCookies: "" });
  expect(dispatched[1].routingHints?.contextUnknown).toBeUndefined();
});

test("a timed-out batch item is unknown but another item's available context survives", async () => {
  vi.useFakeTimers();
  const pending = Promise.withResolvers<void>();
  readCookies = (scope) => {
    if (scope.url !== url) return Promise.resolve([{ name: "session", value: "available" }]);
    pending.resolve();
    return new Promise(() => {});
  };
  const other = new URL("/known.zip", url).href;
  const referrer = "https://oa.example.com/page";
  const send = downloadManualUrls([url, other], referrer, 11);
  await pending.promise;
  vi.advanceTimersByTime(500);
  await send;
  const [unknown, known] = batches[0];
  expect(unknown).toMatchObject({ url, referrer, cookies: "", routingHints: { contextUnknown: true } });
  expect(known).toMatchObject({ url: other, cookies: "session=available" });
  expect(known.routingHints?.contextUnknown).toBeUndefined();
});
