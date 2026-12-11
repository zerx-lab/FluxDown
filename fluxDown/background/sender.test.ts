import { beforeEach, describe, expect, mock, test } from "bun:test";
import { createStorageArea } from "@/utils/storage-mock.test-util";
import type { ApiResponse, DownloadRequest } from "@/utils/native-messaging";

const local = createStorageArea();
const sync = createStorageArea();
mock.module("wxt/browser", () => ({
  browser: {
    storage: { local, sync },
    runtime: { getPlatformInfo: async () => ({ os: "linux" }) },
    cookies: { getAll: async () => [] },
    alarms: { get: async () => undefined, create: async () => {}, clear: async () => {} },
  },
}));

// 显式列出 download-dispatch 的全部导出：bun 的 mock.module 进程内共享，其它测试文件
// （host-page-scripts.test.ts）也会替换它，所以不能依赖「真实模块」的导出。
const dispatched: DownloadRequest[] = [];
let dispatchResponse: ApiResponse | undefined;
mock.module("@/utils/download-dispatch", () => ({
  checkFluxDownAvailable: async () => true,
  checkFluxDownAvailableWithRetry: async () => true,
  checkRemoteAvailable: async () => false,
  effectiveRemoteMode: async () => "off",
  isUnreachableFailure: () => false,
  sendBatchDownloadRequest: async () => ({ success: true, channel: "local" }),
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
  probeAppReachable: async () => true,
}));
mock.module("./tasks", () => ({ maybeArmTaskPollForChannel: () => {} }));

// 必须先 mock 再加载被测模块（与 host-page-scripts.test.ts 同一约定），故此处动态导入。
const { browserReplayContext, sendToFluxDown } = await import("./sender");
const { t } = await import("@/utils/i18n");
const { extractAuthFromCache, requestHeaderCache, requestRecordCache } = await import("./request-cache");
const { carryAcrossRedirect, recordCapturedRequest } = await import("./request-record");

// 去重状态是模块级的（3s 窗口），每个用例用独立 URL 隔离。
let seq = 0;
let url = "";
const form = (id: string) => ({ kind: "formData" as const, fields: { id: [id] } });
const post = (id: string) => recordCapturedRequest(requestRecordCache, url, "POST", form(id), Date.now());

beforeEach(() => {
  url = `https://oa.example.com/api/export?case=${(seq += 1)}`;
  dispatched.length = 0;
  dispatchResponse = undefined;
  requestRecordCache.clear();
  requestHeaderCache.clear();
});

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
