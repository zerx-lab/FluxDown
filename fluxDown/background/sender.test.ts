import { beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import { createStorageArea } from "@/utils/storage-mock.test-util";
import type { ApiResponse, DownloadRequest } from "@/utils/native-messaging";
import type { Browser } from "wxt/browser";

const local = createStorageArea();
const sync = createStorageArea();
const browserDownload = mock(async (_options: { url: string }) => 1);
const checkFluxDownAvailableWithRetry = mock(async () => true);
const notification = mock((_options: { message: string }) => {});
const remoteUrl = "https://handoff.example.com";
const cancel = mock(async (_id: number) => {});
type DetermineFilename = Parameters<NonNullable<typeof import("wxt/browser").browser.downloads.onDeterminingFilename>["addListener"]>[0];
const addFilenameListener = mock((_listener: DetermineFilename) => {});
await local.set({ remoteSettings: { remoteUrl } });
await sync.set({ settings: { enabled: true, interceptMode: "all", fallbackOnReject: true, notifyRemoteTask: false } });
mock.module("wxt/browser", () => ({
  browser: {
    storage: { local, sync },
    runtime: { getPlatformInfo: async () => ({ os: "linux" }) },
    cookies: { getAll: async () => [] },
    downloads: {
      download: browserDownload,
      cancel,
      onCreated: { addListener: () => {}, removeListener: () => {} },
      onDeterminingFilename: { addListener: addFilenameListener, removeListener: () => {} },
    },
    notifications: { create: notification },
    webRequest: { onHeadersReceived: {} },
    alarms: { get: async () => undefined, create: async () => {}, clear: async () => {} },
  },
}));

// 显式列出 download-dispatch 的全部导出：bun 的 mock.module 进程内共享，其它测试文件
// （host-page-scripts.test.ts）也会替换它，所以不能依赖「真实模块」的导出。
const dispatched: DownloadRequest[] = [];
let response: ApiResponse;
mock.module("@/utils/download-dispatch", () => ({
  checkFluxDownAvailable: async () => true,
  checkFluxDownAvailableWithRetry,
  checkRemoteAvailable: async () => false,
  effectiveRemoteMode: async () => "off",
  isUnreachableFailure: ({ message }: ApiResponse) => message === "app_not_reached" || message === "timeout",
  sendBatchDownloadRequest: async () => ({ success: true, channel: "local" }),
  warmupNativeHost: () => {},
  sendDownloadRequest: async (request: DownloadRequest) => {
    dispatched.push(request);
    return response;
  },
}));
mock.module("./tasks", () => ({ maybeArmTaskPollForChannel: () => {} }));

// 必须先 mock 再加载被测模块（与 host-page-scripts.test.ts 同一约定），故此处动态导入。
const { fallbackAfterSendFailure, sendToFluxDown } = await import("./sender");
const { extractAuthFromCache, requestHeaderCache, requestRecordCache } = await import("./request-cache");
const { carryAcrossRedirect, recordCapturedRequest } = await import("./request-record");
const { isAppKnownDown, markAppUp } = await import("./breaker");

// 去重状态是模块级的（3s 窗口），每个用例用独立 URL 隔离。
let seq = 0;
let url = "";
const form = (id: string) => ({ kind: "formData" as const, fields: { id: [id] } });
const post = (id: string) => recordCapturedRequest(requestRecordCache, url, "POST", form(id), Date.now());

beforeEach(() => {
  url = `https://oa.example.com/api/export?case=${(seq += 1)}`;
  dispatched.length = 0;
  response = { success: true, channel: "local" };
  browserDownload.mockClear();
  checkFluxDownAvailableWithRetry.mockClear();
  notification.mockClear();
  markAppUp();
  requestRecordCache.clear();
  requestHeaderCache.clear();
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
    post("1");
    await sendToFluxDown({ url, origin: "intercept" });
    post("2");
    const second = await sendToFluxDown({ url, origin: "intercept" });
    expect(second.success).toBe(true);
    expect(dispatched.map((r) => r.method)).toEqual(["POST", "POST"]);
    expect(dispatched.map((r) => r.body)).toEqual([form("1"), form("2")]);
  });

  test("同 URL、同 POST body 的重复自动拦截仍只送达一次", async () => {
    post("1");
    await sendToFluxDown({ url, origin: "intercept" });
    post("1");
    await sendToFluxDown({ url, origin: "intercept" });
    expect(dispatched).toHaveLength(1);
  });

  test("同 URL 的 GET 与 POST 互不去重", async () => {
    await sendToFluxDown({ url, origin: "intercept" });
    post("1");
    await sendToFluxDown({ url, origin: "intercept" });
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

test("confirmed non-delivery replays an intercepted download even if the app is now reachable", async () => {
  response = { success: false, channel: "local", message: "app_not_reached" };
  const result = await sendToFluxDown({ url, origin: "intercept" });
  await fallbackAfterSendFailure(url, undefined, false, undefined, result);

  expect(checkFluxDownAvailableWithRetry).toHaveBeenCalledTimes(1);
  expect(browserDownload.mock.calls).toEqual([[{ url }]]);

  await fallbackAfterSendFailure(url, undefined, false, "local", result);
  expect(browserDownload).toHaveBeenCalledTimes(1);
});

test("an unavailable automatic route opens the breaker without replaying the uncertain download", async () => {
  const { setInterceptListenersActive } = await import("./intercept");
  setInterceptListenersActive(true);
  const [[onFilename]] = addFilenameListener.mock.calls;
  setInterceptListenersActive(false);
  cancel.mockClear();
  checkFluxDownAvailableWithRetry.mockResolvedValueOnce(false);
  response = { success: false, channel: "local", message: "timeout", deliveryUncertain: true };
  const result = await sendToFluxDown({ url, origin: "intercept" });
  await fallbackAfterSendFailure(url, undefined, false, undefined, result);

  expect(checkFluxDownAvailableWithRetry).toHaveBeenCalledTimes(1);
  expect(isAppKnownDown()).toBe(true);
  const nextDownload = {
    id: 129301, url: `${url}&next`, filename: "next.zip", mime: "application/zip", fileSize: 10_000_000,
  } as Browser.downloads.DownloadItem;
  await new Promise<void>((suggest) => { onFilename(nextDownload, () => suggest()); });

  expect(cancel).not.toHaveBeenCalled();
  expect(dispatched).toHaveLength(1);
  expect(browserDownload).not.toHaveBeenCalled();
});

test("a reachable automatic route stays available after an uncertain remote delivery", async () => {
  response = { success: false, channel: "remote", message: "remote_unreachable", deliveryUncertain: true };
  expect(await sendToFluxDown({ url, origin: "intercept" })).toMatchObject({ deliveryUncertain: true });

  expect(checkFluxDownAvailableWithRetry).toHaveBeenCalledTimes(1);
  expect(isAppKnownDown()).toBe(false);
  expect(browserDownload).not.toHaveBeenCalled();
});

test("uncertain explicit or manual sends do not probe or open the automatic breaker", async () => {
  response = { success: false, channel: "local", message: "timeout", deliveryUncertain: true };
  const manual = await sendToFluxDown({ url });
  await fallbackAfterSendFailure(url, undefined, false, undefined, manual);
  const explicit = await sendToFluxDown({ url, origin: "intercept", channel: "local" });
  await fallbackAfterSendFailure(url, undefined, false, "local", explicit);

  expect(checkFluxDownAvailableWithRetry).not.toHaveBeenCalled();
  expect(isAppKnownDown()).toBe(false);
  expect(browserDownload).not.toHaveBeenCalled();
});

test("failed remote captures notify for GETs with original request context and replay only the public GET", async () => {
  const { installCaptureTracker } = await import("./capture-tracker");
  installCaptureTracker();
  const auth = `${url}&auth`;
  const referrer = `${url}&referrer`;
  const cookie = `${url}&cookie`;
  const capturedUA = `${url}&ua`;
  const plain = `${url}&plain`;
  for (const [target, headers, cookies] of [
    [auth, { Authorization: "Bearer session" }, ""],
    [cookie, {}, "session=abc"],
    [capturedUA, { "User-Agent": "Captured agent" }, ""],
  ] as const) {
    requestHeaderCache.set(target, { headers, cookies, ts: Date.now(), navigationPreload: false });
  }
  const contexts = [
    { url: auth },
    { url: referrer, referrer: "https://oa.example.com/export" },
    { url: cookie },
    { url: capturedUA },
    { url: plain },
  ];
  const failed = Object.fromEntries(contexts.map(({ url }) => [url, "failed"]));
  const statusFetch = spyOn(globalThis, "fetch").mockImplementation(async () =>
    Response.json({ success: true, data: { statuses: failed } }),
  );
  let finish!: () => void;
  const replayed = new Promise<void>((resolve) => { finish = resolve; });
  browserDownload.mockImplementation(async (options) => {
    if (options.url === plain) finish();
    return 1;
  });
  let deadline: ReturnType<typeof setTimeout> | undefined;
  try {
    for (const context of contexts) {
      response = {
        success: true, channel: "remote", captureTarget: { remoteUrl },
        data: { transactionIds: [context.url] },
      };
      await sendToFluxDown({ ...context, origin: "intercept" });
    }
    await Promise.race([
      replayed,
      new Promise<never>((_, reject) => {
        deadline = setTimeout(() => reject(new Error("Public capture was not replayed")), 3_500);
      }),
    ]);

    expect(statusFetch.mock.calls.map(([target]) => target)).toEqual([`${remoteUrl}/download/status`]);
    expect(notification.mock.calls.map(([options]) => options.message)).toEqual([auth, referrer, cookie, capturedUA]);
    expect(browserDownload.mock.calls).toEqual([[{ url: plain }]]);
  } finally {
    clearTimeout(deadline);
    statusFetch.mockRestore();
    browserDownload.mockImplementation(async () => 1);
  }
});

test("candidate, single resource, and page handoff preserve uncertain delivery", async () => {
  const { downloadCandidate, downloadResources, handoffPage } = await import("./downloads");
  const { getResources, ingestResources, removeTab, syncTabPageUrl } = await import("./tab-state");
  const { buildTabView } = await import("./tab-view");
  const { allRows } = await import("./view-model");
  const tabId = 1293;
  const page = "https://example.org/watch";
  const video = "https://example.org/video.mp4";
  response = { success: false, channel: "local", message: "timeout", deliveryUncertain: true };
  syncTabPageUrl(tabId, page, "document");
  try {
    ingestResources(tabId, page, [{
      url: video, type: "video", mimeType: "video/mp4", detectedBy: "webRequest", size: 9_000_000,
    }]);
    const [resource] = getResources(tabId);
    const [row] = allRows(await buildTabView(tabId, { withHandoff: false }));

    const uncertain = { success: false, channel: "local", deliveryUncertain: true };
    expect(await downloadCandidate(tabId, row.candidate.id, undefined, undefined)).toMatchObject(uncertain);
    expect(await downloadResources(tabId, [resource.id], undefined)).toMatchObject(uncertain);
    expect(await handoffPage(tabId)).toMatchObject(uncertain);
    expect(dispatched.map((request) => request.url)).toEqual([video, video, page]);
  } finally {
    removeTab(tabId);
  }
});

test("synthetic UA keeps the legacy header, but captured UA cannot be dropped for routing", async () => {
  await sendToFluxDown({ url });
  requestHeaderCache.set(url, {
    cookies: "",
    headers: { "uSeR-aGeNt": navigator.userAgent },
    ts: Date.now(),
    navigationPreload: false,
  });
  await sendToFluxDown({ url });

  expect(dispatched[0].headers).toEqual({ "User-Agent": navigator.userAgent });
  expect(dispatched[0].browserUserAgentFallback).toBe(true);
  expect(dispatched[1].headers).toEqual({ "uSeR-aGeNt": navigator.userAgent });
  expect(dispatched[1].browserUserAgentFallback).toBeUndefined();
});

test("request header cache prefers the exact URL and restricts cross-origin fallback", async () => {
  const cacheHeaders = (key: string, token: string) =>
    requestHeaderCache.set(key, {
      cookies: `session=${token}`,
      headers: {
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
      },
      ts: Date.now(),
      navigationPreload: false,
    });
  const sameOrigin = "https://oa.example.com:443/start";
  const otherOrigin = "https://oa.example.com:8443/start";
  cacheHeaders(sameOrigin, "same");
  cacheHeaders(otherOrigin, "other");

  await sendToFluxDown({ url, originalUrl: otherOrigin });
  await sendToFluxDown({ url, originalUrl: sameOrigin });
  cacheHeaders(url, "final");
  cacheHeaders(sameOrigin, "same");
  await sendToFluxDown({ url, originalUrl: sameOrigin });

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
  const now = Date.now();
  const allowedHeaders = { Accept: "application/pdf", "Sec-Fetch-Mode": "navigate" };
  const authHeaders = { Authorization: "Bearer first", "X-Session": "first" };
  recordCapturedRequest(requestRecordCache, source, "POST", body, now);
  carryAcrossRedirect(requestRecordCache, source, url, status, now);
  requestHeaderCache.set(source, {
    cookies: "session=first",
    headers: { ...allowedHeaders, ...authHeaders },
    ts: now,
    navigationPreload: false,
  });

  await sendToFluxDown({ url, originalUrl: source, origin: "intercept" });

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

test("an empty exact cache record still wins, and an invalid or non-HTTP(S) hop cannot supply fallback", () => {
  const source = "https://source.example/start";
  const entry = { cookies: "", headers: { Accept: "application/octet-stream" }, ts: Date.now(), navigationPreload: false };
  const empty = { cookies: undefined, headers: undefined };
  requestHeaderCache.set(source, entry);
  requestHeaderCache.set(url, { ...entry, headers: {} });
  expect(extractAuthFromCache(url, source)).toEqual(empty);

  requestHeaderCache.delete(url);
  expect(extractAuthFromCache(url, source)).toEqual({ ...empty, headers: entry.headers });
  expect(extractAuthFromCache(`blob:${url}`, source)).toEqual(empty);
  for (const unsupported of [`blob:${url}`, "not-a-url"]) {
    requestHeaderCache.set(unsupported, entry);
    expect(extractAuthFromCache(url, unsupported)).toEqual(empty);
  }
});
