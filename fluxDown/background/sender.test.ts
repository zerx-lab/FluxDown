import { beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import { createStorageArea } from "@/utils/storage-mock.test-util";
import type { ApiResponse, DownloadRequest } from "@/utils/native-messaging";
import type { Browser } from "wxt/browser";

const local = createStorageArea();
const sync = createStorageArea();
const browserDownload = mock(async (_options: Browser.downloads.DownloadOptions) => 1);
let exerciseRealRouting = false;
const checkFluxDownAvailableWithRetry = mock(async () =>
  exerciseRealRouting ? probeLiveRoutes() : true,
);
const notification = mock((_options: { message: string }) => {});
const remoteUrl = "https://handoff.example.com";
const remoteToken = "connection-for-routing-test";
const nativeDownloadUrls: string[] = [];
let nativeDownloadReply: Record<string, unknown> | undefined;
const cancel = mock(async (_id: number) => {});
type DetermineFilename = Parameters<NonNullable<typeof import("wxt/browser").browser.downloads.onDeterminingFilename>["addListener"]>[0];
const addFilenameListener = mock((_listener: DetermineFilename) => {});
type BeforeRequest = Parameters<typeof import("wxt/browser").browser.webRequest.onBeforeRequest.addListener>[0];
const addBeforeRequest = mock((_listener: BeforeRequest) => {});
type BeforeRedirect = Parameters<typeof import("wxt/browser").browser.webRequest.onBeforeRedirect.addListener>[0];
const addBeforeRedirect = mock((_listener: BeforeRedirect) => {});
type SendHeaders = Parameters<typeof import("wxt/browser").browser.webRequest.onSendHeaders.addListener>[0];
const addSendHeaders = mock((_listener: SendHeaders) => {});
const remoteVerified = new Bun.CryptoHasher("sha256")
  .update(JSON.stringify([remoteUrl, remoteToken])).digest("hex");
await local.set({ remoteSettings: { remoteUrl, remoteToken, remoteMode: "fallback", remoteVerified } });
await sync.set({ settings: {
  enabled: true, interceptMode: "all", fallbackOnCancel: true, fallbackOnReject: true,
  askExcludeAfterCancels: false, notifyRemoteTask: false,
} });
mock.module("wxt/browser", () => ({
  browser: {
    storage: { local, sync },
    runtime: {
      getPlatformInfo: async () => ({ os: "linux" }),
      connectNative: () => {
        let onMessage: (reply: object) => void;
        return {
          onMessage: { addListener: (listener: typeof onMessage) => { onMessage = listener; } },
          onDisconnect: { addListener: () => {} },
          disconnect: () => {},
          postMessage: ({ action, url, msg_id }: { action: string; url?: string; msg_id: number }) => {
            if (action === "download" && url) nativeDownloadUrls.push(url);
            // A timeout after the host received the download, and two failed ping attempts.
            const reply = action === "download" ? nativeDownloadReply : undefined;
            queueMicrotask(() => onMessage({ success: false, message: "timeout", ...reply, msg_id }));
          },
        };
      },
    },
    cookies: { getAll: async () => [] },
    tabs: { create: async () => { throw new Error("Browser refused protocol navigation"); } },
    downloads: {
      download: browserDownload,
      cancel,
      search: async () => [{ state: "in_progress" }],
      erase: async () => [],
      onCreated: { addListener: () => {}, removeListener: () => {} },
      onDeterminingFilename: { addListener: addFilenameListener, removeListener: () => {} },
    },
    notifications: { create: notification },
    webRequest: {
      onBeforeRequest: { addListener: addBeforeRequest },
      onBeforeRedirect: { addListener: addBeforeRedirect },
      onSendHeaders: { addListener: addSendHeaders },
      onHeadersReceived: {},
    },
    alarms: { get: async () => undefined, create: async () => {}, clear: async () => {} },
  },
}));
const {
  sendDownloadRequest: sendViaLiveRoutes,
  checkFluxDownAvailableWithRetry: probeLiveRoutes,
} = await import("@/utils/download-dispatch");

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
  sendDownloadRequest: async (
    request: DownloadRequest,
    channel?: import("@/utils/download-dispatch").DispatchTarget,
    automatic?: boolean,
  ) => {
    dispatched.push(request);
    if (exerciseRealRouting) return sendViaLiveRoutes(request, channel, automatic);
    return response;
  },
}));
mock.module("./tasks", () => ({ maybeArmTaskPollForChannel: () => {} }));

// 必须先 mock 再加载被测模块（与 host-page-scripts.test.ts 同一约定），故此处动态导入。
const { fallbackAfterSendFailure, sendToFluxDown } = await import("./sender");
const { extractAuthFromCache, installRequestCache, requestHeaderCache, requestRecordCache, sawNetworkRequest } = await import("./request-cache");
const { isAppKnownDown, markAppUp } = await import("./breaker");

// 去重状态是模块级的（3s 窗口），每个用例用独立 URL 隔离。
let seq = 0;
let url = "";
const form = (id: string) => ({ kind: "formData" as const, fields: { id: [id] } });
const post = (id: string) => {
  requestRecordCache.record(id, url, "POST", form(id), Date.now());
  return requestRecordCache.getForRequest(url, id);
};

const sentHeaders = (headers: Record<string, string>, cookies = "") =>
  ({ headers, cookies, ts: Date.now(), navigationPreload: false });

function listenForRequests() {
  const intervals = spyOn(globalThis, "setInterval");
  addBeforeRequest.mockClear();
  addBeforeRedirect.mockClear();
  addSendHeaders.mockClear();
  try {
    installRequestCache();
  } finally {
    for (const result of intervals.mock.results) {
      if (result.type === "return") clearInterval(result.value);
    }
    intervals.mockRestore();
  }
  return {
    onBeforeRequest: addBeforeRequest.mock.calls[0][0],
    onBeforeRedirect: addBeforeRedirect.mock.calls[0][0],
    onSendHeaders: addSendHeaders.mock.calls[0][0],
  };
}

async function listenForFilenames() {
  const { setInterceptListenersActive } = await import("./intercept");
  const { getCachedProfiles, getCachedSettings } = await import("./settings-cache");
  const { loadServiceWorkerScopes } = await import("./sw-scopes");
  await Promise.all([getCachedSettings(), getCachedProfiles(), loadServiceWorkerScopes()]);
  addFilenameListener.mockClear();
  cancel.mockClear();
  setInterceptListenersActive(true);
  const [[onFilename]] = addFilenameListener.mock.calls;
  setInterceptListenersActive(false);
  return onFilename;
}

const downloadItem = (id: number, downloadUrl = url, finalUrl?: string) => ({
  id, url: downloadUrl, finalUrl, filename: "archive.zip",
  mime: "application/zip", fileSize: 10_000_000,
} as Browser.downloads.DownloadItem);

function authorizedPost(id: string, credential: string) {
  requestRecordCache.record(id, url, "POST", form("same"), Date.now());
  requestRecordCache.recordHeaders(id, url, "POST", sentHeaders({
    Authorization: credential,
    "Content-Type": "application/x-www-form-urlencoded",
  }));
  return requestRecordCache.getForRequest(url, id);
}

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

test("same-URL captures with the same body but distinct credentials do not share a send", async () => {
  await Promise.all([
    sendToFluxDown({ url, origin: "intercept", capturedRequest: authorizedPost("first", "Bearer first") }),
    sendToFluxDown({ url, origin: "intercept", capturedRequest: authorizedPost("second", "Bearer second") }),
  ]);
  expect(dispatched.map((request) => request.headers?.Authorization).sort()).toEqual([
    "Bearer first", "Bearer second",
  ]);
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
    const first = sendToFluxDown({ url, origin: "intercept", capturedRequest: post("1") });
    const second = await sendToFluxDown({ url, origin: "intercept", capturedRequest: post("2") });
    expect((await first).success).toBe(true);
    expect(second.success).toBe(true);
    expect(dispatched.map((r) => r.method)).toEqual(["POST", "POST"]);
    expect(dispatched.map((r) => r.body)).toEqual([form("1"), form("2")]);
  });

  test("同 URL、同 POST body 的重复自动拦截仍只送达一次", async () => {
    await sendToFluxDown({ url, origin: "intercept", capturedRequest: post("1") });
    await sendToFluxDown({ url, origin: "intercept", capturedRequest: post("1") });
    expect(dispatched).toHaveLength(1);
  });

  test("同 URL 的 GET 与 POST 互不去重", async () => {
    await sendToFluxDown({ url, origin: "intercept" });
    await sendToFluxDown({ url, origin: "intercept", capturedRequest: post("1") });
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

test("confirmed non-delivery restores an authenticated download once for duplicate interceptions", async () => {
  const headers = { Authorization: "Bearer session", Range: "bytes=0-2047", "User-Agent": navigator.userAgent };
  requestHeaderCache.set(url, { headers, cookies: "", ts: Date.now(), navigationPreload: false });
  response = { success: false, channel: "local", message: "app_not_reached" };
  const input = { url, filename: "capture.zip", origin: "intercept" as const };
  await Promise.all([
    sendToFluxDown({ ...input, downloadId: 1 }),
    sendToFluxDown({ ...input, downloadId: 2 }),
  ]);

  expect(dispatched.map((request) => request.url)).toEqual([url]);
  expect(checkFluxDownAvailableWithRetry).toHaveBeenCalledTimes(1);
  expect(browserDownload.mock.calls).toEqual([[{
    url, filename: "capture.zip", headers: [
      { name: "Range", value: headers.Range },
      { name: "Authorization", value: headers.Authorization },
    ],
  }]]);
});

test("confirmed non-delivery restores captured POST body and its original content type", async () => {
  const json = '{"export":42}';
  const contentType = "application/json";
  requestRecordCache.record("raw", url, "POST", { kind: "raw", bytesB64: btoa(json) }, Date.now());
  requestRecordCache.recordHeaders("raw", url, "POST", sentHeaders({ "Content-Type": contentType }));
  response = { success: false, channel: "local", message: "app_not_reached" };
  await sendToFluxDown({ url, origin: "intercept", capturedRequest: requestRecordCache.getForRequest(url, "raw") });

  expect(browserDownload.mock.calls).toEqual([[{
    url, method: "POST", body: json, headers: [{ name: "Content-Type", value: contentType }],
  }]]);
});

test.each([
  ["not sent", { deliveryNotSent: true }, true],
  ["business rejection", {}, false],
  ["uncertain", { deliveryUncertain: true }, false],
] as const)("automatic local %s respects the distinction from a rejection", async (_label, flags, restores) => {
  const { getCachedSettings } = await import("./settings-cache");
  const settings = await getCachedSettings();
  const previous = settings.fallbackOnReject;
  settings.fallbackOnReject = false;
  try {
    response = { success: false, channel: "local", message: "capture unavailable", ...flags };
    await sendToFluxDown({ url, origin: "intercept" });

    expect(browserDownload.mock.calls).toEqual(restores ? [[{ url }]] : []);
  } finally {
    settings.fallbackOnReject = previous;
  }
});

test("confirmed non-delivery notifies instead of replacing a credentialed request with a context-free GET", async () => {
  requestHeaderCache.set(url, {
    headers: {}, cookies: "session=private", ts: Date.now(), navigationPreload: false,
  });
  response = { success: false, channel: "local", message: "app_not_reached" };
  await sendToFluxDown({ url, origin: "intercept" });

  expect(browserDownload).not.toHaveBeenCalled();
  expect(notification.mock.calls.map(([options]) => options.message)).toContain(url);
});

test("a source page and captured browser defaults do not block public GET recovery", async () => {
  const referrer = "https://oa.example.com/source";
  const headers = {
    "Sec-Fetch-Site": "none",
    "Sec-Fetch-Mode": "navigate",
    "Sec-CH-UA-Mobile": "?0",
    "User-Agent": navigator.userAgent,
  };
  requestHeaderCache.set(url, { headers, cookies: "", ts: Date.now(), navigationPreload: false });
  response = { success: false, channel: "local", message: "app_not_reached" };
  await sendToFluxDown({ url, referrer, origin: "intercept" });

  expect(dispatched[0]).toMatchObject({ referrer, headers });
  expect(browserDownload.mock.calls).toEqual([[{ url }]]);
});

test.each([
  ["Referer", "https://oa.example.com/auth"],
  ["Sec-Fetch-Site", "same-origin"],
  ["Sec-Fetch-Site", "same-site"],
  ["Sec-Fetch-Site", "cross-site"],
  ["Sec-Fetch-Dest", "document"],
  ["Sec-Fetch-User", "?1"],
])("Chromium leaves the native download intact when %s: %s cannot be restored", async (name, value) => {
  const onFilename = await listenForFilenames();
  requestRecordCache.recordHeaders("get", url, "GET", sentHeaders({
    [name]: value, "Sec-Fetch-Mode": "navigate",
  }));
  const suggest = mock(() => {});
  onFilename(downloadItem(130000 + seq), suggest);

  expect(suggest).toHaveBeenCalledTimes(1);
  expect(cancel).not.toHaveBeenCalled();
  expect(dispatched).toEqual([]);
});

test("a rule supplies Referer to FluxDown without preventing takeover or changing browser recovery", async () => {
  const onFilename = await listenForFilenames();
  const { getEngine } = await import("./rules-store");
  const referer = "https://oa.example.com/source";
  const headers = spyOn(getEngine(), "requestHeaders").mockReturnValue({ Referer: referer });
  const item = downloadItem(129307);
  requestRecordCache.recordHeaders("get", url, "GET", sentHeaders({ "Sec-Fetch-Dest": "empty" }));
  response = { success: false, channel: "local", message: "app_not_reached" };
  try {
    onFilename(item, () => {});
    await Bun.sleep(0);

    expect(cancel.mock.calls).toEqual([[item.id]]);
    expect(dispatched[0]).toMatchObject({ url, headers: { Referer: referer } });
    expect(browserDownload.mock.calls).toEqual([[{ url, filename: item.filename }]]);
  } finally {
    headers.mockRestore();
  }
});

test("Chromium binds a POST and its headers before cancellation, even when another request replaces the URL cache", async () => {
  const onFilename = await listenForFilenames();
  const { onBeforeRequest, onSendHeaders } = listenForRequests();
  const navigation = { url, method: "POST", type: "main_frame", tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  const sendRequest = (requestId: string, json: string, contentType: string) => {
    const bytes = new TextEncoder().encode(json).buffer as ArrayBuffer;
    onBeforeRequest({ ...navigation, requestId, requestBody: { raw: [{ bytes }] } });
    onSendHeaders({ ...navigation, requestId, requestHeaders: [
      { name: "Content-Type", value: contentType },
      { name: "Authorization", value: `Bearer ${requestId}` },
    ] });
  };
  const firstBody = '{"first":42}';
  sendRequest("first", firstBody, "application/json");
  cancel.mockImplementationOnce(async () => {
    sendRequest("second", '{"second":42}', "application/ld+json");
  });
  response = { success: false, channel: "local", message: "app_not_reached" };

  onFilename(downloadItem(129308), () => {});
  await Bun.sleep(0);

  expect(dispatched[0]).toMatchObject({
    url, body: { kind: "raw", bytesB64: btoa(firstBody) },
    headers: { "Content-Type": "application/json", Authorization: "Bearer first" },
  });
  expect(browserDownload.mock.calls).toEqual([[{
    url, filename: "archive.zip", method: "POST", body: firstBody,
    headers: [
      { name: "Content-Type", value: "application/json" },
      { name: "Authorization", value: "Bearer first" },
    ],
  }]]);
});

test("Chromium cannot take over a service-worker download using a previous transfer's network evidence", async () => {
  const onFilename = await listenForFilenames();
  const { rememberServiceWorkerScope } = await import("./sw-scopes");
  url = new URL(`/transfer-${seq}`, url).href;
  rememberServiceWorkerScope(url);
  const { onSendHeaders } = listenForRequests();
  const observeRequest = (requestId: string) => onSendHeaders({
    url, requestId, method: "GET", type: "main_frame",
    tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0,
    requestHeaders: [{ name: "Authorization", value: "Bearer session" }],
  });

  observeRequest("first");
  const first = downloadItem(129310);
  const synthetic = downloadItem(129311);
  const suggestSynthetic = mock(() => {});
  let oldNetworkEvidence: boolean | undefined;
  cancel.mockImplementationOnce(async () => {
    // The original cancel is still pending, and the worker has sent no new request.
    oldNetworkEvidence = sawNetworkRequest(url);
    onFilename(synthetic, suggestSynthetic);
    observeRequest("second");
  });
  onFilename(first, () => {});
  await Bun.sleep(0);

  expect(oldNetworkEvidence).toBe(false);
  expect(sawNetworkRequest(url)).toBe(true);
  expect(suggestSynthetic).toHaveBeenCalledTimes(1);
  expect(cancel.mock.calls).toEqual([[first.id]]);
  expect(dispatched.map((request) => request.url)).toEqual([url]);

  // A repeated callback for the old item cannot claim the newly observed request.
  onFilename(first, () => {});
  const second = downloadItem(129312);
  onFilename(second, () => {});
  await Bun.sleep(0);

  expect(cancel.mock.calls).toEqual([[first.id], [second.id]]);
  expect(dispatched.map((request) => request.headers?.Authorization)).toEqual(["Bearer session", "Bearer session"]);
});

test("an overlapping GET cannot replace the headers of a same-URL POST in Chromium", async () => {
  const onFilename = await listenForFilenames();
  const { onBeforeRequest, onSendHeaders } = listenForRequests();
  const navigation = { url, type: "main_frame", tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  const post = { ...navigation, method: "POST", requestId: "post" };
  onBeforeRequest({ ...post, requestBody: { formData: { id: ["42"] } } });
  onSendHeaders({ ...post, requestHeaders: [{ name: "Content-Type", value: "application/x-www-form-urlencoded" }] });
  const get = { ...navigation, method: "GET", requestId: "get" };
  onBeforeRequest(get);
  onSendHeaders({ ...get, requestHeaders: [{ name: "Authorization", value: "Bearer get" }] });
  const suggest = mock(() => {});

  onFilename(downloadItem(129309), suggest);

  expect(suggest).toHaveBeenCalledTimes(1);
  expect(cancel).not.toHaveBeenCalled();
  expect(dispatched).toEqual([]);
});

test("a default-channel menu link is handed off even when a header rule supplies Referer", async () => {
  const { setInterceptListenersActive } = await import("./intercept");
  const { linkCapture } = await import("./link-capture");
  const { getEngine } = await import("./rules-store");
  const referrer = "https://oa.example.com/source";
  const headers = spyOn(getEngine(), "requestHeaders").mockImplementation(() => ({ Referer: referrer }));
  addFilenameListener.mockClear();
  cancel.mockClear();
  setInterceptListenersActive(true);
  const [[onFilename]] = addFilenameListener.mock.calls;
  setInterceptListenersActive(false);
  try {
    const claimed = linkCapture.capture({ url, referrer });
    const { onBeforeRequest, onSendHeaders } = listenForRequests();
    const probe = { url, requestId: "menu-probe", method: "GET", type: "main_frame", tabId: 1,
      frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
    onBeforeRequest(probe);
    onSendHeaders({ ...probe, requestHeaders: [] });
    onFilename({
      id: 1, url, filename: "archive.zip", mime: "application/zip", fileSize: 10_000_000,
    } as Browser.downloads.DownloadItem, () => {});
    expect(await claimed).toBe(true);
    await Bun.sleep(0);

    expect(cancel.mock.calls).toEqual([[1]]);
    expect(dispatched).toHaveLength(1);
    expect(dispatched[0]).toMatchObject({ url, referrer, headers: { Referer: referrer } });
    onFilename(downloadItem(129344), () => {});
    await Bun.sleep(0);
    expect(cancel.mock.calls).toEqual([[1]]);
    expect(dispatched).toHaveLength(1);
  } finally {
    headers.mockRestore();
  }
});

test("Chromium leaves a fresh multipart POST in the browser instead of sending an older form", async () => {
  const onFilename = await listenForFilenames();
  const { onBeforeRequest, onSendHeaders } = listenForRequests();
  const navigation = { url, method: "POST", type: "main_frame", tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  onBeforeRequest({ ...navigation, requestId: "first", requestBody: { formData: { id: ["42"] } } });
  onSendHeaders({ ...navigation, requestId: "first", requestHeaders: [
    { name: "Content-Type", value: "application/x-www-form-urlencoded" },
  ] });
  onBeforeRequest({
    ...navigation, requestId: "second",
    requestBody: { raw: [{ bytes: new ArrayBuffer(1) }, { bytes: new ArrayBuffer(2) }] },
  });

  onSendHeaders({ ...navigation, requestId: "second", requestHeaders: [
    { name: "Content-Type", value: "multipart/form-data; boundary=example" },
  ] });
  const suggest = mock(() => {});
  onFilename(downloadItem(129303), suggest);

  expect(suggest).toHaveBeenCalledTimes(1);
  expect(cancel).not.toHaveBeenCalled();
  expect(dispatched).toEqual([]);
});

test.each([true, false])("Chromium preserves an overlapping redirected POST when the body is available: %s", async (available) => {
  const onFilename = await listenForFilenames();
  const { onBeforeRequest, onBeforeRedirect, onSendHeaders } = listenForRequests();
  const source = new URL("/start", url).href;
  const nav = { method: "POST", type: "main_frame", tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  onBeforeRequest({
    ...nav, url: source, requestId: "first",
    ...(available ? { requestBody: { formData: { id: ["first"] } } } : {}),
  });
  onBeforeRequest({ ...nav, url: source, requestId: "second", requestBody: { formData: { id: ["second"] } } });
  onBeforeRedirect({
    ...nav, url: source, redirectUrl: url, requestId: "first",
    statusCode: 307, statusLine: "HTTP/1.1 307 Temporary Redirect", fromCache: false,
  });
  onBeforeRequest({ ...nav, url, requestId: "first" });
  onSendHeaders({ ...nav, url, requestId: "first", requestHeaders: [
    { name: "Content-Type", value: "application/x-www-form-urlencoded" },
  ] });

  const id = available ? 129305 : 129306;
  onFilename(downloadItem(id, source, url), () => {});
  await Bun.sleep(0);

  expect(cancel.mock.calls).toEqual(available ? [[id]] : []);
  if (available) expect(dispatched[0]).toMatchObject({ url, method: "POST", body: form("first") });
  else expect(dispatched).toEqual([]);
});

test.each(["manual", "intercept"] as const)(
  "refused protocol navigation restores an eligible %s send exactly once",
  async (mode) => {
    const { getCachedSettings } = await import("./settings-cache");
    const settings = await getCachedSettings();
    const previous = settings.enableFluxdownProtocol;
    settings.enableFluxdownProtocol = true;
    try {
      const origin = mode === "intercept" ? mode : undefined;
      const input = { url, origin, filename: "archive.zip" };
      const send = sendToFluxDown(input);
      const [first] = await Promise.all(origin ? [send, sendToFluxDown(input)] : [send]);
      expect(first.success).toBe(false);
      expect(first.deliveryUncertain).toBeUndefined();
      await fallbackAfterSendFailure(first);
      await fallbackAfterSendFailure(first);
      expect(dispatched).toEqual([]);
      expect(checkFluxDownAvailableWithRetry).not.toHaveBeenCalled();
      expect(browserDownload.mock.calls).toEqual([[{ url, filename: input.filename }]]);
    } finally {
      settings.enableFluxdownProtocol = previous;
    }
  },
);

test("an explicit channel does not restore confirmed non-delivery", async () => {
  response = { success: false, channel: "local", message: "app_not_reached" };
  const result = await sendToFluxDown({ url, channel: "local" });
  await fallbackAfterSendFailure(result);
  expect(checkFluxDownAvailableWithRetry).not.toHaveBeenCalled();
  expect(browserDownload).not.toHaveBeenCalled();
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
  await fallbackAfterSendFailure(result);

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

test("only a definite native pre-send refusal can fall back to the configured remote", async () => {
  const remoteDownloadUrls: string[] = [];
  const remote = spyOn(globalThis, "fetch").mockImplementation(async (target, init) => {
    if (target !== `${remoteUrl}/download`) throw new Error(`Unexpected fetch: ${target}`);
    remoteDownloadUrls.push(JSON.parse(String(init?.body)).url);
    return Response.json({ success: true });
  });
  nativeDownloadUrls.length = 0;
  const request = { url, filename: "", referrer: "" };
  const message = "capture unavailable";
  try {
    nativeDownloadReply = { message, not_sent: true };
    expect(await sendViaLiveRoutes(request)).toMatchObject({ success: true, channel: "remote" });

    nativeDownloadReply = { message };
    expect(await sendViaLiveRoutes(request)).toMatchObject({ success: false, channel: "local" });

    nativeDownloadReply = { message, not_sent: true, data: { deliveryStatus: "uncertain" } };
    expect(await sendViaLiveRoutes(request)).toMatchObject({
      success: false, channel: "local", deliveryUncertain: true,
    });
    expect(nativeDownloadUrls).toEqual([url, url, url]);
    expect(remoteDownloadUrls).toEqual([url]);
  } finally {
    nativeDownloadReply = undefined;
    remote.mockRestore();
  }
});

test("automatic HTTP not_sent restores the download with business-rejection fallback disabled", async () => {
  const { getCachedSettings } = await import("./settings-cache");
  const settings = await getCachedSettings();
  const previous = settings.fallbackOnReject;
  const remote = spyOn(globalThis, "fetch").mockImplementation(async (target) => {
    if (target !== `${remoteUrl}/download`) throw new Error(`Unexpected fetch: ${target}`);
    return Response.json({ code: "not_sent", message: "capture unavailable" }, { status: 503 });
  });
  settings.fallbackOnReject = false;
  nativeDownloadReply = { message: "capture unavailable", not_sent: true };
  exerciseRealRouting = true;
  checkFluxDownAvailableWithRetry.mockResolvedValueOnce(true);
  try {
    expect(await sendToFluxDown({ url, origin: "intercept" })).toMatchObject({
      success: false, channel: "remote", deliveryNotSent: true,
    });
    expect(browserDownload.mock.calls).toEqual([[{ url }]]);
  } finally {
    settings.fallbackOnReject = previous;
    nativeDownloadReply = undefined;
    exerciseRealRouting = false;
    remote.mockRestore();
  }
});

test("a failed local retry probe routes only the next automatic capture straight to the healthy fallback", async () => {
  const remoteDownloadUrls: string[] = [];
  const remote = spyOn(globalThis, "fetch").mockImplementation(async (target, init) => {
    if (target === `${remoteUrl}/ping`) return Response.json({ app: "fluxdown" });
    if (target === `${remoteUrl}/download`) {
      remoteDownloadUrls.push(JSON.parse(String(init?.body)).url);
      return Response.json({ success: true });
    }
    throw new Error(`Unexpected fetch: ${target}`);
  });
  exerciseRealRouting = true;
  nativeDownloadUrls.length = 0;
  try {
    const first = url;
    const next = `${url}&next`;
    const explicit = `${url}&explicit`;
    expect(await sendToFluxDown({ url: first, origin: "intercept" })).toMatchObject({
      success: false, channel: "local", deliveryUncertain: true,
    });
    expect(isAppKnownDown()).toBe(false);
    expect(await sendToFluxDown({ url: next, origin: "intercept" })).toMatchObject({
      success: true, channel: "remote",
    });
    expect(await sendToFluxDown({ url: explicit, channel: "local" })).toMatchObject({
      success: false, channel: "local", deliveryUncertain: true,
    });
    expect(nativeDownloadUrls).toEqual([first, explicit]);
    expect(remoteDownloadUrls).toEqual([next]);
    expect(browserDownload).not.toHaveBeenCalled();
  } finally {
    exerciseRealRouting = false;
    remote.mockRestore();
  }
});

test("uncertain explicit or manual sends do not probe or open the automatic breaker", async () => {
  response = { success: false, channel: "local", message: "timeout", deliveryUncertain: true };
  const manual = await sendToFluxDown({ url });
  await fallbackAfterSendFailure(manual);
  const explicit = await sendToFluxDown({ url, origin: "intercept", channel: "local" });
  await fallbackAfterSendFailure(explicit);

  expect(checkFluxDownAvailableWithRetry).not.toHaveBeenCalled();
  expect(isAppKnownDown()).toBe(false);
  expect(browserDownload).not.toHaveBeenCalled();
});

test("canceled remote captures replay a public GET with only the default UA but keep required context", async () => {
  const { installCaptureTracker } = await import("./capture-tracker");
  installCaptureTracker();
  const auth = `${url}&auth`;
  const referrer = `${url}&referrer`;
  const cookie = `${url}&cookie`;
  const capturedUA = `${url}&ua`;
  const plain = `${url}&plain`;
  for (const [target, headers, cookies] of [
    [auth, { Authorization: "Bearer session" }, ""],
    [referrer, { Referer: "https://oa.example.com/export" }, ""],
    [cookie, {}, "session=abc"],
    [capturedUA, { "User-Agent": "Captured agent" }, ""],
    [plain, { "User-Agent": navigator.userAgent, "Sec-Fetch-Mode": "navigate" }, ""],
  ] as const) {
    requestHeaderCache.set(target, { headers, cookies, ts: Date.now(), navigationPreload: false });
  }
  const contexts = [
    { url: auth },
    { url: referrer },
    { url: cookie },
    { url: capturedUA },
    { url: plain, referrer: "https://oa.example.com/source" },
  ];
  const rejected = Object.fromEntries(contexts.map(({ url }) => [url, "rejected"]));
  const statusFetch = spyOn(globalThis, "fetch").mockImplementation(async () =>
    Response.json({ success: true, data: { statuses: rejected } }),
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

test("an uncertain magnet opens the breaker and only future clicks delegate to the system handler", async () => {
  const { downloadInterceptedMagnet } = await import("./downloads");
  const first = "magnet:?xt=urn:btih:0000000000000000000000000000000000000001";
  const next = "magnet:?xt=urn:btih:0000000000000000000000000000000000000002";
  response = { success: false, channel: "local", message: "timeout", deliveryUncertain: true };
  checkFluxDownAvailableWithRetry.mockResolvedValueOnce(false);

  const uncertain = await downloadInterceptedMagnet(first, "https://oa.example.com/", undefined);
  const bypassed = await downloadInterceptedMagnet(next, "https://oa.example.com/", undefined);
  expect(uncertain).toMatchObject({ success: false, deliveryUncertain: true });
  expect(bypassed).toEqual({ success: false });
  expect(dispatched.map((request) => request.url)).toEqual([first]);
  expect(browserDownload).not.toHaveBeenCalled();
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
] as const)("%i %s redirects send the final request's own headers and retained POST body", async (status, scope) => {
  const sameOrigin = scope === "同源";
  const source = sameOrigin ? new URL("/start", url).href : "https://source.example/start";
  const body = form("redirected");
  const now = Date.now();
  requestRecordCache.record("redirected", source, "POST", body, now);
  requestRecordCache.redirect("redirected", source, url, "POST", status, now);
  const targetHeaders = { "Content-Type": "application/x-www-form-urlencoded", Authorization: "Bearer final" };
  requestRecordCache.recordHeaders("redirected", url, "POST", sentHeaders(targetHeaders));
  requestHeaderCache.set(source, sentHeaders({ Authorization: "Bearer source" }, "session=source"));

  await sendToFluxDown({
    url, originalUrl: source, origin: "intercept", capturedRequest: requestRecordCache.getForRequest(url, "redirected"),
  });

  expect(dispatched[0]).toMatchObject({
    url,
    method: "POST",
    body,
    cookies: "",
  });
  expect(dispatched[0].headers).toEqual({
    ...targetHeaders,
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
