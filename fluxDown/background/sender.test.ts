import { beforeEach, describe, expect, mock, test } from "bun:test";
import { createStorageArea } from "@/utils/storage-mock.test-util";
import type { DownloadRequest } from "@/utils/native-messaging";
import type { Browser } from "wxt/browser";

const local = createStorageArea();
const sync = createStorageArea();
const restored: Browser.downloads.DownloadOptions[] = [];
mock.module("wxt/browser", () => ({
  browser: {
    storage: { local, sync },
    runtime: { getPlatformInfo: async () => ({ os: "linux" }) },
    cookies: { getAll: async () => [] },
    downloads: { download: async (options: Browser.downloads.DownloadOptions) => restored.push(options) },
    alarms: { get: async () => undefined, create: async () => {}, clear: async () => {} },
  },
}));

// 显式列出 download-dispatch 的全部导出：bun 的 mock.module 进程内共享，其它测试文件
// （host-page-scripts.test.ts）也会替换它，所以不能依赖「真实模块」的导出。
const dispatched: DownloadRequest[] = [];
let dispatchSucceeds = true;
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
    return { success: dispatchSucceeds, channel: "local", message: dispatchSucceeds ? undefined : "rejected" };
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
const { fallbackAfterSendFailure, prepareBrowserRequest, sendToFluxDown } = await import("./sender");
const { requestHeaderCache, requestRecordCache } = await import("./request-cache");
const { carryAcrossRedirect, recordCapturedRequest } = await import("./request-record");

// 去重状态是模块级的（3s 窗口），每个用例用独立 URL 隔离。
let seq = 0;
let url = "";
const form = (id: string) => ({ kind: "formData" as const, fields: { id: [id] } });

function post(id: string, firstHop = url, status = 307) {
  const now = Date.now();
  recordCapturedRequest(requestRecordCache, id, firstHop, "POST", form(id), now);
  if (firstHop === url) return;
  carryAcrossRedirect(requestRecordCache, id, firstHop, url, status, now);
  const method = status === 307 || status === 308 ? "POST" : "GET";
  recordCapturedRequest(requestRecordCache, id, url, method, undefined, now);
}

function intercept(firstHop?: string, downloadId = 1) {
  const browserRequest = prepareBrowserRequest({ url, firstUrl: firstHop });
  if (browserRequest === false) throw new Error("unexpected ambiguous download");
  return sendToFluxDown({ url, browserRequest, browserOriginalUrl: firstHop, origin: "intercept", downloadId });
}

beforeEach(() => {
  url = `https://oa.example.com/api/export?case=${(seq += 1)}`;
  dispatched.length = 0;
  restored.length = 0;
  dispatchSucceeds = true;
  requestHeaderCache.clear();
  requestRecordCache.clear();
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

  test("同 URL 但已用 requestId 识别的两个 POST 不会被合并", async () => {
    for (const id of ["1", "2"]) post(id);
    const sends = ["1", "2"].map((requestId) => {
      const browserRequest = prepareBrowserRequest({ url, requestId, method: "POST" });
      if (browserRequest === false) throw new Error("unexpected unmatched requestId");
      return sendToFluxDown({ url, browserRequest, origin: "intercept" });
    });
    await Promise.all(sends);
    expect(dispatched.map((r) => r.method)).toEqual(["POST", "POST"]);
    expect(dispatched.map((r) => r.body)).toEqual([form("1"), form("2")]);
  });

  test("无首跳的直接 POST 仍可回放，同一事务的重复下载项只送达一次", async () => {
    post("1");
    const original = intercept();
    const duplicate = intercept(undefined, 2);
    expect(duplicate).toBe(original);
    await original;
    expect(intercept(undefined, 3)).toBe(original);
    expect(dispatched).toHaveLength(1);
    expect(dispatched[0]).toMatchObject({ url, method: "POST", body: form("1") });
    expect(dispatched[0].browserOriginalUrl).toBeUndefined();
  });

  test("同 URL 的 GET 与 POST 互不去重", async () => {
    await sendToFluxDown({ url, origin: "intercept" });
    post("1");
    await intercept();
    expect(dispatched.map((r) => r.method)).toEqual([undefined, "POST"]);
  });

  test("并发 307/308 汇聚后仍各自发送自己的快照，重复下载项只复用本事务", async () => {
    const firstHop = "https://oa.example.com/submit/1";
    const secondHop = "https://oa.example.com/submit/2";
    post("1", firstHop);
    post("2", secondHop, 308);
    for (const id of ["1", "2"]) {
      const record = requestRecordCache.get(id)!;
      requestRecordCache.set(id, { ...record, auth: { cookies: `session=${id}`, headers: { "X-Export": id } } });
    }
    const first = intercept(firstHop);
    expect(requestRecordCache.get("1")?.consumed).toBe(true);
    expect(requestRecordCache.get("2")?.consumed).toBeUndefined();
    const second = intercept(secondHop, 2);
    expect(intercept(firstHop, 3)).toBe(first);
    await Promise.all([first, second]);
    expect(dispatched.map((r) => [r.url, r.browserOriginalUrl, r.method, r.body, r.cookies, r.headers?.["X-Export"]])).toEqual([
      [url, firstHop, "POST", form("1"), "session=1", "1"],
      [url, secondHop, "POST", form("2"), "session=2", "2"],
    ]);
  });

  test("301/302/303 转 GET 的下载与保体 POST 可并发到达同一终点", async () => {
    const firstHop = "https://oa.example.com/submit/retained";
    const statuses = [301, 302, 303];
    const getHops = statuses.map((status) => `https://oa.example.com/submit/${status}`);
    post("retained", firstHop);
    for (const [i, status] of statuses.entries()) post(String(status), getHops[i], status);
    await Promise.all([intercept(firstHop), ...getHops.map((first) => intercept(first))]);
    expect(dispatched.map((r) => [r.url, r.browserOriginalUrl, r.method, r.body])).toEqual([
      [url, firstHop, "POST", form("retained")],
      ...getHops.map((first) => [url, first, undefined, undefined]),
    ]);
  });

  test("并发失败的两个 POST 各自恢复一次，重复下载项不触发第二次回退", async () => {
    dispatchSucceeds = false;
    const firstHop = "https://oa.example.com/submit/1";
    const secondHop = "https://oa.example.com/submit/2";
    post("1", firstHop);
    post("2", secondHop);
    await Promise.all([firstHop, secondHop, firstHop].map(async (browserOriginalUrl) => {
      const request = prepareBrowserRequest({ url, firstUrl: browserOriginalUrl });
      if (!request) throw new Error("unexpected unmatched POST");
      const outcome = await sendToFluxDown({ url, browserOriginalUrl, browserRequest: request, origin: "intercept" });
      expect(outcome.success).toBe(false);
      await fallbackAfterSendFailure(url, undefined, { outcome, request });
    }));
    expect(restored.map((r) => [r.url, r.method, r.body])).toEqual([
      [url, "POST", "id=1"], [url, "POST", "id=2"],
    ]);
  });

  test("手动发送与带 channel 的发送不去重", async () => {
    await sendToFluxDown({ url });
    await sendToFluxDown({ url });
    await sendToFluxDown({ url, origin: "intercept", channel: "local" });
    await sendToFluxDown({ url, origin: "intercept", channel: "local" });
    expect(dispatched).toHaveLength(4);
  });
});

test("first-hop metadata does not change the replay URL or POST association", async () => {
  const browserOriginalUrl = "https://oa.example.com/submit";
  recordCapturedRequest(requestRecordCache, "direct-post", browserOriginalUrl, "POST", form("1"), Date.now());
  await sendToFluxDown({ url, originalUrl: browserOriginalUrl, browserOriginalUrl });
  await sendToFluxDown({ url, originalUrl: browserOriginalUrl });

  expect(dispatched[0]).toMatchObject({ url, browserOriginalUrl });
  expect(dispatched[0].method).toBeUndefined();
  expect(dispatched[0].body).toBeUndefined();
  expect(dispatched[1].browserOriginalUrl).toBeUndefined();
});
