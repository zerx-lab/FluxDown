import { beforeEach, describe, expect, mock, test } from "bun:test";
import { createStorageArea } from "@/utils/storage-mock.test-util";
import type { DownloadRequest } from "@/utils/native-messaging";
import type { Browser } from "wxt/browser";
import type { SendOutcome } from "./sender";

const local = createStorageArea();
const sync = createStorageArea();
const restored: Browser.downloads.DownloadOptions[] = [];
const androidPlatform = Promise.withResolvers<{ os: "android" }>();
mock.module("wxt/browser", () => ({
  browser: {
    storage: { local, sync },
    runtime: { getPlatformInfo: () => androidPlatform.promise },
    cookies: { getAll: async () => [] },
    downloads: { download: async (options: Browser.downloads.DownloadOptions) => restored.push(options) },
    alarms: { get: async () => undefined, create: async () => {}, clear: async () => {} },
  },
}));

// 显式列出 download-dispatch 的全部导出：bun 的 mock.module 进程内共享，其它测试文件
// （host-page-scripts.test.ts）也会替换它，所以不能依赖「真实模块」的导出。
const dispatched: DownloadRequest[] = [];
let dispatchSucceeds = true;
let dispatchThrows = false;
let appReachable = true;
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
    if (dispatchThrows) throw new Error("dispatch disconnected");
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
  probeAppReachable: async () => appReachable,
}));
mock.module("./tasks", () => ({ maybeArmTaskPollForChannel: () => {} }));

// 必须先 mock 再加载被测模块（与 host-page-scripts.test.ts 同一约定），故此处动态导入。
const { captureAfterBrowserCancellation, fallbackAfterSendFailure, prepareBrowserDownloadRequest, prepareBrowserRequest, sendToFluxDown } = await import("./sender");
const { requestHeaderCache, requestRecordCache } = await import("./request-cache");
const { carryAcrossRedirect, observeRequestHop, recordCapturedRequest, REQUEST_RECORD_TTL_MS } = await import("./request-record");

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
  dispatchThrows = false;
  appReachable = true;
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

  test("桌面协议模式不接管需回放的 POST；不影响普通 GET 和原生通道", () => {
    post("post");
    const protocol = { enableFluxdownProtocol: true, android: false };
    expect(prepareBrowserRequest({ url, firstUrl: url }, { ...protocol, chromiumDownload: true })).toBe(false);
    expect(prepareBrowserRequest({ url }, protocol)).toBe(false);
    expect(prepareBrowserRequest({ url, requestId: "post", method: "POST" }, protocol)).toBe(false);
    expect(requestRecordCache.get("post")?.consumed).toBeFalsy();
    expect(prepareBrowserRequest({ url, firstUrl: url }, { chromiumDownload: true }))
      .toMatchObject({ requestId: "post", method: "POST" });
    const getUrl = `${url}&get`;
    recordCapturedRequest(requestRecordCache, "get", getUrl, "GET", undefined, Date.now());
    expect(prepareBrowserRequest({ url: getUrl, firstUrl: getUrl }, protocol))
      .toMatchObject({ requestId: "get", method: "GET" });
  });

  test("Chromium 冷启动等待确认 Android，Firefox 未知平台不抢占回放请求", async () => {
    post("post");
    const protocol = { enableFluxdownProtocol: true };
    const navigation = { url, requestId: "post", method: "POST" };
    expect(prepareBrowserRequest(navigation, protocol)).toBe(false);
    const pending = prepareBrowserDownloadRequest({ url, firstUrl: url }, { ...protocol, chromiumDownload: true });
    expect(pending).toBeInstanceOf(Promise);
    expect(requestRecordCache.get("post")?.consumed).toBeFalsy();
    recordCapturedRequest(requestRecordCache, "get", url, "GET", undefined, Date.now());
    androidPlatform.resolve({ os: "android" });
    expect(await pending).toMatchObject({ requestId: "post", method: "POST", body: form("post") });
    expect(prepareBrowserRequest(navigation, { ...protocol, android: true }))
      .toMatchObject({ requestId: "post", method: "POST" });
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

  test("共享一次 GET 投递失败的下载项仅回退一次", async () => {
    dispatchSucceeds = false;
    await Promise.all([1, 2].map(async (id) => {
      const outcome = await intercept(undefined, id);
      expect(outcome.success).toBe(false);
      await fallbackAfterSendFailure(url, undefined, { outcome });
    }));
    expect(dispatched.map((entry) => entry.url)).toEqual([url]);
    expect(restored.map((entry) => [entry.url, entry.method])).toEqual([[url, undefined]]);
  });

  test("共享一次 GET 投递抛异常的下载项仅回退一次", async () => {
    dispatchThrows = true;
    appReachable = false;
    await Promise.all([1, 2].map(async (id) => {
      const outcome = await intercept(undefined, id);
      expect(outcome.success).toBe(false);
      expect(outcome.rejection).toBeUndefined();
      await fallbackAfterSendFailure(url, undefined, { outcome });
    }));
    expect(dispatched.map((entry) => entry.url)).toEqual([url]);
    expect(restored.map((entry) => [entry.url, entry.method])).toEqual([[url, undefined]]);
  });

  test("手动发送与带 channel 的发送不去重", async () => {
    await sendToFluxDown({ url });
    await sendToFluxDown({ url });
    await sendToFluxDown({ url, origin: "intercept", channel: "local" });
    await sendToFluxDown({ url, origin: "intercept", channel: "local" });
    expect(dispatched).toHaveLength(4);
  });
});

test("a late expired GET is left in the browser instead of reusing a consumed POST", async () => {
  const now = Date.now();
  recordCapturedRequest(requestRecordCache, "slow-get", url, "GET", undefined, now - REQUEST_RECORD_TTL_MS - 1);
  requestRecordCache.prune(now);
  post("post");
  await intercept(url);
  observeRequestHop(requestRecordCache, "slow-get", url, "GET", Date.now());
  expect(prepareBrowserRequest({ url, firstUrl: url }, { chromiumDownload: true })).toBe(false);
  expect(dispatched).toEqual([expect.objectContaining({ url, method: "POST", body: form("post") })]);
});

describe("Chrome 浏览器取消前绑定回放事务", () => {
  function capture(requestId: string, downloadId: number, cancel: () => Promise<boolean>) {
    const request = prepareBrowserRequest({ url, requestId, method: "POST" }, { chromiumDownload: true });
    if (!request) throw new Error("unexpected unmatched POST");
    return captureAfterBrowserCancellation(request, cancel, async () => {
      let outcome: SendOutcome | undefined;
      try {
        outcome = await sendToFluxDown({ url, browserRequest: request, origin: "intercept", downloadId });
      } catch {
        // 没拿到发送结果时走探活回退。
      }
      if (!outcome?.success) await fallbackAfterSendFailure(url, undefined, { outcome, request });
    });
  }

  for (const throws of [false, true]) {
    test(`第二项取消错峰完成：首项投递${throws ? "抛错" : "失败"}后仍只回放一次`, async () => {
      dispatchSucceeds = false;
      dispatchThrows = throws;
      appReachable = false;
      post("1");
      const slowCancellation = Promise.withResolvers<boolean>();
      const cancellations: number[] = [];

      const first = capture("1", 1, async () => {
        cancellations.push(1);
        return true;
      });
      const second = capture("1", 2, () => {
        cancellations.push(2);
        return slowCancellation.promise;
      });
      expect(cancellations).toEqual([1, 2]);
      expect(await first).toBe(true);
      expect(dispatched).toHaveLength(1);
      expect(restored).toHaveLength(1);

      // 此时 sender 的失败去重项已经删除，第二项才完成自己的取消。
      slowCancellation.resolve(true);
      expect(await second).toBe(true);
      expect(dispatched).toHaveLength(1);
      expect(restored.map((entry) => [entry.url, entry.method, entry.body])).toEqual([
        [url, "POST", "id=1"],
      ]);
    });
  }

  test("同终点的不同 requestId 各自拥有投递结果", async () => {
    post("1");
    post("2");
    await Promise.all([
      capture("1", 1, async () => true),
      capture("2", 2, async () => true),
    ]);
    expect(dispatched.map((request) => request.body)).toEqual([form("1"), form("2")]);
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
