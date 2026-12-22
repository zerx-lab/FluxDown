import { afterEach, beforeEach, describe, expect, mock, spyOn, test, vi, type Mock } from "bun:test";
import { createStorageArea } from "@/utils/storage-mock.test-util";
import type { ApiResponse, DownloadRequest } from "@/utils/native-messaging";
import type { Browser, browser as BrowserApi } from "wxt/browser";
import { remoteSendDownloadRequest } from "@/utils/remote-server";
import { BrowserDownloadSourceCapture } from "./browser-download-source";
import type { PersistedTab } from "./tab-restore";

const local = createStorageArea();
const sync = createStorageArea();
const storage = { local, sync, session: undefined as ReturnType<typeof createStorageArea> | undefined };
const browserDownload = mock(async (_options: Browser.downloads.DownloadOptions) => 1);
const notification = mock((_options: { message: string }) => {});
const remoteUrl = "https://handoff.example.com";
const remoteToken = "connection-for-routing-test";
const nativeDownloadUrls: string[] = [];
const nmhFrames: Record<string, unknown>[] = [];
let nativeBatchReply: Record<string, unknown> | undefined;
const nativeTaskReplies: Record<string, unknown>[] = [];
const nativeTaskPosts: { action: string; taskId?: string; op?: string; connection: object }[] = [];
let nativeDownloadReply: Record<string, unknown> | undefined;
let heldNativeDownload: { url: string; reply?: (data?: object) => void } | undefined;
const availableDownloads = new Map<number, Browser.downloads.DownloadItem>();
const erasedDownloads = new Set<number>();
async function interruptDownload(id: number) {
  const item = availableDownloads.get(id);
  availableDownloads.set(id, { ...item, id, state: "interrupted" } as Browser.downloads.DownloadItem);
}
const cancel = mock(interruptDownload);
async function searchAvailableDownloads({ id }: Browser.downloads.DownloadQuery) {
  if (id !== undefined && erasedDownloads.has(id)) return [];
  const item = id === undefined ? undefined : availableDownloads.get(id);
  return [item ?? { state: "in_progress" } as Browser.downloads.DownloadItem];
}
const search = mock(searchAvailableDownloads);
type DownloadChanged = Parameters<typeof BrowserApi.downloads.onChanged.addListener>[0];
const downloadChangedListeners = new Set<DownloadChanged>();
const downloadErasedListeners = new Set<(id: number) => void>();
function emitDownloadChanged(id: number, change: Omit<Parameters<DownloadChanged>[0], "id">) {
  for (const listener of downloadChangedListeners) listener({ id, ...change });
}
const addCreatedListener = mock((_listener: (item: Browser.downloads.DownloadItem) => void) => {});
type DetermineFilename = Parameters<NonNullable<typeof import("wxt/browser").browser.downloads.onDeterminingFilename>["addListener"]>[0];
const addFilenameListener = mock((_listener: DetermineFilename) => {});
type BeforeRequest = Parameters<typeof import("wxt/browser").browser.webRequest.onBeforeRequest.addListener>[0];
const addBeforeRequest = mock((_listener: BeforeRequest) => {});
type BeforeRedirect = Parameters<typeof import("wxt/browser").browser.webRequest.onBeforeRedirect.addListener>[0];
const addBeforeRedirect = mock((_listener: BeforeRedirect) => {});
type SendHeaders = Parameters<typeof import("wxt/browser").browser.webRequest.onSendHeaders.addListener>[0];
const addSendHeaders = mock((_listener: SendHeaders) => {});
type HeadersReceived = Parameters<typeof import("wxt/browser").browser.webRequest.onHeadersReceived.addListener>[0];
const addHeadersReceived = mock((_listener: HeadersReceived) => {});
type Completed = Parameters<typeof import("wxt/browser").browser.webRequest.onCompleted.addListener>[0];
const addCompleted = mock((_listener: Completed) => {});
const remoteVerified = new Bun.CryptoHasher("sha256")
  .update(JSON.stringify([remoteUrl, remoteToken])).digest("hex");
const settingsFixture = {
  enabled: true, interceptMode: "all", fallbackOnCancel: true, fallbackOnReject: true, enableFluxdownProtocol: false,
  askExcludeAfterCancels: false, notifyRemoteTask: false, archiveBlobDataDownloads: true,
  remoteUrl, remoteToken, remoteMode: "fallback", remoteVerified,
} as const;
mock.module("wxt/browser", () => ({
  browser: {
    storage,
    runtime: {
      id: "test-extension",
      getPlatformInfo: async () => ({ os: "linux" }),
      sendMessage: async ({ type }: { type: string }) => {
        if (type === "diagnostics-record") return { ok: true };
        throw new Error(`Unexpected runtime message: ${type}`);
      },
      connectNative: () => {
        const connection = {};
        let onMessage: (reply: object) => void;
        let connected = true;
        return {
          onMessage: { addListener: (listener: typeof onMessage) => { onMessage = listener; } },
          onDisconnect: { addListener: () => {} },
          disconnect: () => { connected = false; },
          postMessage: (frame: Record<string, unknown>) => {
            nmhFrames.push(frame);
            const { action, url, items, msg_id, taskId, op } = frame as {
              action: string; url?: string; items?: { url: string }[]; msg_id: number; taskId?: string; op?: string;
            };
            const firstUrl = action === "batch_download" ? items?.[0]?.url : action === "download" ? url : undefined;
            if (firstUrl) nativeDownloadUrls.push(firstUrl);
            let reply = action === "download" ? nativeDownloadReply : action === "batch_download" ? nativeBatchReply : undefined;
            if (action === "task_op" || action === "open_file" || action === "reveal_file") {
              nativeTaskPosts.push({ action, taskId, op, connection });
              reply = nativeTaskReplies.shift();
            }
            const receive = () => {
              if (connected) onMessage({ success: false, message: "timeout", ...reply, msg_id });
            };
            if (heldNativeDownload && firstUrl === heldNativeDownload.url) {
              heldNativeDownload.reply = (data) => { if (connected) onMessage({ success: true, msg_id, data }); };
            } else {
              queueMicrotask(receive);
            }
          },
        };
      },
    },
    cookies: {
      getAll: async (): Promise<Browser.cookies.Cookie[]> => [],
      getAllCookieStores: async () => [{ id: "test-store", tabIds: [11, 1293, 18201] }],
    },
    tabs: {
      query: async () => [{ id: 1, url: "https://site.example/watch" }],
      create: async () => { throw new Error("Browser refused protocol navigation"); },
    },
    scripting: { executeScript: async () => [] },
    downloads: {
      download: browserDownload,
      cancel,
      search,
      erase: async ({ id }: Browser.downloads.DownloadQuery) => {
        if (id === undefined) return [];
        availableDownloads.delete(id);
        erasedDownloads.add(id);
        for (const listener of downloadErasedListeners) listener(id);
        return [id];
      },
      onChanged: { addListener: (listener: DownloadChanged) => downloadChangedListeners.add(listener) },
      onErased: { addListener: (listener: (id: number) => void) => downloadErasedListeners.add(listener) },
      onCreated: { addListener: addCreatedListener, removeListener: () => {} },
      onDeterminingFilename: { addListener: addFilenameListener, removeListener: () => {} },
    },
    notifications: { create: notification },
    webRequest: {
      onBeforeRequest: { addListener: addBeforeRequest },
      onBeforeRedirect: { addListener: addBeforeRedirect },
      onSendHeaders: { addListener: addSendHeaders },
      onCompleted: { addListener: addCompleted },
      onErrorOccurred: { addListener: () => {} },
      onHeadersReceived: { addListener: addHeadersReceived },
    },
    alarms: { get: async () => undefined, create: async () => {}, clear: async () => {} },
  },
}));
const dispatch = await import("@/utils/download-dispatch");
const { sendDownloadRequest: sendViaLiveRoutes, checkFluxDownAvailableWithRetry: probeLiveRoutes } = dispatch;

const dispatched: DownloadRequest[] = [];
let response: ApiResponse;
let sendDownloadRequest: Mock<typeof sendViaLiveRoutes>;
let checkFluxDownAvailableWithRetry: Mock<typeof probeLiveRoutes>;
let restoreWarmup: () => void;

// Load after installing the browser fixture; dispatch spies are scoped to each test.
const { canTakeOverDownload, canUseLegacyProtocol, fallbackAfterSendFailure, manualReplayContext, sendToFluxDown } = await import("./sender");
const nativeMessaging = await import("@/utils/native-messaging");
const { isHandoffOwnedDownload } = await import("./browser-handoff");
const { extractAuthFromCache, installRequestCache, requestHeaderCache, requestRecordCache, sawNetworkRequest } = await import("./request-cache");
const { isBodylessGet } = await import("./request-record");
const { isAppKnownDown, markAppDown, markAppUp } = await import("./breaker");
const { getCachedSettings, getCachedProfiles } = await import("./settings-cache");
const { DEFAULT_SITE_PROFILE } = await import("@/utils/site-profiles");
const tabState = await import("./tab-state");
const { linkCapture } = await import("./link-capture");
let restoreSettings: () => void;

// 去重状态是模块级的（3s 窗口），每个用例用独立 URL 隔离。
let seq = 0;
let url = "";
let responseTime = 0;

const sentHeaders = (headers: Record<string, string>, cookies = "", cookiesHidden = false) =>
  ({ headers, cookies, cookiesHidden, ts: Date.now(), navigationPreload: false, referrer: headers.Referer });

function capturedGet(id: string, headers: Record<string, string> = {}, cookies = "", target = url) {
  requestRecordCache.record(id, target, "GET", undefined, Date.now());
  requestRecordCache.recordHeaders(id, target, "GET", sentHeaders(headers, cookies));
  const record = requestRecordCache.getForRequest(target, id);
  if (!isBodylessGet(record)) throw new Error("Fixture did not record a GET");
  return record;
}

function listenForRequests() {
  const intervals = spyOn(globalThis, "setInterval");
  addBeforeRequest.mockClear();
  addBeforeRedirect.mockClear();
  addSendHeaders.mockClear();
  addHeadersReceived.mockClear();
  addCompleted.mockClear();
  try {
    installRequestCache(() => false);
  } finally {
    for (const result of intervals.mock.results) {
      if (result.type === "return") clearInterval(result.value);
    }
    intervals.mockRestore();
  }
  return {
    onBeforeRequest: addBeforeRequest.mock.calls[0][0],
    onBeforeRedirect: addBeforeRedirect.mock.calls[0][0],
    onSendHeaders(details: Parameters<SendHeaders>[0]) {
      if (!requestRecordCache.getForRequest(details.url, details.requestId)) {
        addBeforeRequest.mock.calls[0][0](details);
      }
      addSendHeaders.mock.calls[0][0](details);
    },
    onCompleted: addCompleted.mock.calls[0][0],
    respond(
      request: Pick<Parameters<HeadersReceived>[0], "url" | "requestId" | "method" | "type" | "tabId" | "frameId" | "parentFrameId">,
      mime = "application/zip",
      timeStamp = responseTime,
      statusCode = 200,
      headers: Browser.webRequest.HttpHeader[] = [],
    ) {
      addHeadersReceived.mock.calls[0][0]({
        ...request, timeStamp, statusCode, statusLine: `HTTP/1.1 ${statusCode}`,
        responseHeaders: [{ name: "Content-Type", value: mime }, ...headers],
      });
    },
  };
}

async function listenForDownloadEvents() {
  const { setInterceptListenersActive } = await import("./intercept");
  const { getCachedProfiles, getCachedSettings } = await import("./settings-cache");
  const { loadServiceWorkerScopes } = await import("./sw-scopes");
  await Promise.all([getCachedSettings(), getCachedProfiles(), loadServiceWorkerScopes()]);
  addFilenameListener.mockClear();
  addCreatedListener.mockClear();
  cancel.mockClear();
  setInterceptListenersActive(true);
  const [[onFilename]] = addFilenameListener.mock.calls;
  const [[onCreated]] = addCreatedListener.mock.calls;
  setInterceptListenersActive(false);
  return { onFilename, onCreated };
}

async function listenForFilenames() {
  return (await listenForDownloadEvents()).onFilename;
}

async function flushBrowserEvents() {
  for (let i = 0; i < 24; i++) await Promise.resolve();
}

const downloadItem = (id: number, downloadUrl = url, finalUrl?: string, startedAt = responseTime + 1) => ({
  id, url: downloadUrl, finalUrl, filename: "archive.zip", startTime: new Date(startedAt).toISOString(),
  mime: "application/zip", fileSize: 10_000_000, state: "in_progress",
  ...(id === 1 ? { byExtensionId: "test-extension" } : {}),
} as Browser.downloads.DownloadItem);

function observeGet(id: string, headers: Record<string, string>, cookies = "", time = responseTime) {
  capturedGet(id, headers, cookies);
  requestRecordCache.recordResponse(id, url, "GET", time, "application/zip", Date.now());
}

function authorizedGet(id: string, credential: string) {
  return capturedGet(id, { Authorization: credential });
}

function observeBrowserHandoff() {
  // Record start requests without leaving a desktop task or poll timer running.
  return spyOn(nativeMessaging, "nmhBrowserDownloadStart")
    .mockResolvedValue({ success: false, message: "unsupported_action" });
}

beforeEach(async () => {
  // The settings module can already be loaded with another file's storage fixture.
  const settings = await getCachedSettings();
  const previous = { ...settings };
  Object.assign(settings, settingsFixture);
  restoreSettings = () => Object.assign(settings, previous);
  url = `https://oa.example.com/api/export?case=${(seq += 1)}`;
  dispatched.length = 0;
  nativeTaskPosts.length = 0;
  nativeTaskReplies.length = 0;
  nmhFrames.length = 0;
  responseTime = Date.now();
  response = { success: true, channel: "local" };
  browserDownload.mockClear();
  search.mockClear();
  availableDownloads.clear();
  erasedDownloads.clear();
  cancel.mockImplementation(interruptDownload);
  sendDownloadRequest = spyOn(dispatch, "sendDownloadRequest").mockImplementation(async (request) => {
    dispatched.push(request);
    return response;
  });
  checkFluxDownAvailableWithRetry = spyOn(dispatch, "checkFluxDownAvailableWithRetry").mockResolvedValue(true);
  const warmup = spyOn(dispatch, "warmupNativeHost").mockImplementation(() => {});
  restoreWarmup = () => warmup.mockRestore();
  notification.mockClear();
  markAppUp();
  requestRecordCache.clear();
  requestHeaderCache.clear();
});

afterEach(() => {
  vi.useRealTimers();
  sendDownloadRequest.mockRestore();
  checkFluxDownAvailableWithRetry.mockRestore();
  restoreWarmup();
  restoreSettings();
});

test("same-URL GET captures with distinct credentials do not share a send", async () => {
  await Promise.all([
    sendToFluxDown({ url, origin: "intercept", capturedRequest: authorizedGet("first", "Bearer first") }),
    sendToFluxDown({ url, origin: "intercept", capturedRequest: authorizedGet("second", "Bearer second") }),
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

  test("same-URL GET captures with identical credentials and different request IDs both reach the app", async () => {
    await Promise.all([
      sendToFluxDown({ url, origin: "intercept", capturedRequest: authorizedGet("first", "Bearer shared") }),
      sendToFluxDown({ url, origin: "intercept", capturedRequest: authorizedGet("second", "Bearer shared") }),
    ]);
    expect(dispatched.map((request) => request.headers?.Authorization)).toEqual(["Bearer shared", "Bearer shared"]);
  });

  test("two sends for the same captured GET transaction share the result", async () => {
    const capturedRequest = authorizedGet("same", "Bearer shared");
    await sendToFluxDown({ url, origin: "intercept", capturedRequest });
    await sendToFluxDown({ url, origin: "intercept", capturedRequest });
    expect(dispatched).toHaveLength(1);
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
  const capturedRequest = capturedGet("same-request", headers);
  response = { success: false, channel: "local", message: "app_not_reached" };
  const input = { url, filename: "capture.zip", origin: "intercept" as const, capturedRequest };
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
    await sendToFluxDown({ url, origin: "intercept", capturedRequest: capturedGet("public") });

    expect(browserDownload.mock.calls).toEqual(restores ? [[{ url }]] : []);
  } finally {
    settings.fallbackOnReject = previous;
  }
});

test("confirmed non-delivery notifies instead of replacing a credentialed request with a context-free GET", async () => {
  response = { success: false, channel: "local", message: "app_not_reached" };
  await sendToFluxDown({ url, origin: "intercept", capturedRequest: capturedGet("private", {}, "session=private") });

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
  response = { success: false, channel: "local", message: "app_not_reached" };
  await sendToFluxDown({ url, referrer, origin: "intercept", capturedRequest: capturedGet("get", headers) });

  expect(dispatched[0]).toMatchObject({ referrer: "", headers });
  expect(browserDownload.mock.calls).toEqual([[{ url }]]);
});

test.each([[140, "en-US,en;q=0.5"], [147, "en-US,en;q=0.9"]] as const)(
  "Firefox %i can reopen a normal tab navigation but not one requiring unreplayable context",
  async (version, languageHeader) => {
    const { browser } = await import("wxt/browser");
    const platform = await import("@/utils/platform");
    const navigatorDescriptor = Object.getOwnPropertyDescriptor(globalThis, "navigator")!;
    const userAgent = `Mozilla/5.0 (Android 14; Mobile; rv:${version}.0) Gecko/${version}.0 Firefox/${version}.0`;
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: { userAgent, language: "en-US", languages: ["en-US", "en"] },
    });
    const downloadsApi = spyOn(platform, "hasDownloadsApi").mockReturnValue(false);
    const navigate = spyOn(browser.tabs, "create").mockResolvedValue({} as Browser.tabs.Tab);
    try {
      const headers = {
        Accept: "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        "Accept-Language": languageHeader,
        "Sec-Fetch-Dest": "document",
        "Sec-Fetch-Mode": "navigate",
        "Sec-Fetch-Site": "same-origin",
        "Upgrade-Insecure-Requests": "1",
        "User-Agent": userAgent,
      };
      const publicGet = capturedGet("public", headers);
      expect(canTakeOverDownload(publicGet)).toBe(true);
      const required: Record<string, string>[] = [
        { Authorization: "Bearer session" },
        { Range: "bytes=0-2047", "If-Range": '"version-1"' },
        { Accept: "application/zip" },
        { "Accept-Language": "en-US,en;q=0.3" },
        { "Sec-Fetch-Dest": "iframe" },
        { "Sec-Fetch-Site": "cross-site" },
        { "Sec-Fetch-User": "?1" },
        { "Upgrade-Insecure-Requests": "0" },
      ];
      for (const [index, override] of required.entries()) {
        expect(canTakeOverDownload(capturedGet(`required-${index}`, { ...headers, ...override }))).toBe(false);
      }
      const { onSendHeaders } = listenForRequests();
      const nav = { url, requestId: "android", method: "GET", type: "main_frame", tabId: 1, frameId: 0,
        parentFrameId: -1, timeStamp: responseTime - 1 } as const;
      for (const requestHeaders of [undefined, [{ name: "Cookie" }], [{ name: "X-File-Token", binaryValue: [0xff] }]]) {
        onSendHeaders({ ...nav, requestHeaders });
        expect(canTakeOverDownload(requestRecordCache.getForRequest(url, nav.requestId))).toBe(false);
      }

      response = { success: false, channel: "local", deliveryNotSent: true };
      await sendToFluxDown({ url, origin: "intercept", capturedRequest: publicGet });

      expect(dispatched[0]?.headers).toEqual(headers);
      expect(navigate.mock.calls).toEqual([[{ url, active: true }]]);
      expect(browserDownload).not.toHaveBeenCalled();
    } finally {
      Object.defineProperty(globalThis, "navigator", navigatorDescriptor);
      downloadsApi.mockRestore();
      navigate.mockRestore();
    }
  },
);

test.each([
  ["Referer", "https://oa.example.com/auth"],
  ["Sec-Fetch-Site", "same-origin"],
  ["Sec-Fetch-Site", "same-site"],
  ["Sec-Fetch-Site", "cross-site"],
  ["Sec-Fetch-Dest", "document"],
  ["Sec-Fetch-User", "?1"],
])("Chromium leaves the native download intact when %s: %s cannot be restored", async (name, value) => {
  const onFilename = await listenForFilenames();
  observeGet("get", { [name]: value, "Sec-Fetch-Mode": "navigate" });
  const suggest = mock(() => {});
  onFilename(downloadItem(130000 + seq), suggest);

  expect(suggest).toHaveBeenCalledTimes(1);
  expect(cancel).not.toHaveBeenCalled();
  expect(dispatched).toEqual([]);
});

test("a page URL and rule-provided Referer do not become the replay Referer", async () => {
  const onFilename = await listenForFilenames();
  const { getEngine } = await import("./rules-store");
  const { browser } = await import("wxt/browser");
  const cookies = spyOn(browser.cookies, "getAll");
  cookies.mockClear();
  const referer = "https://oa.example.com/source";
  const headers = spyOn(getEngine(), "requestHeaders").mockReturnValue({ Referer: referer });
  const item = { ...downloadItem(129307), referrer: referer };
  observeGet("get", {});
  try {
    onFilename(item, () => {});
    await Bun.sleep(0);

    expect(cancel.mock.calls).toEqual([[item.id]]);
    expect(dispatched[0]).toMatchObject({ url, referrer: "", cookies: "", headers: undefined });
    expect(cookies).not.toHaveBeenCalled();
    expect(browserDownload).not.toHaveBeenCalled();
  } finally {
    cookies.mockRestore();
    headers.mockRestore();
  }
});

test("Chromium binds GET headers before cancellation and restores only that transaction on non-delivery", async () => {
  const onFilename = await listenForFilenames();
  const { onSendHeaders, respond } = listenForRequests();
  const nav = { url, method: "GET", type: "main_frame", tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  const observe = (requestId: string) => {
    const request = { ...nav, requestId };
    onSendHeaders({ ...request, requestHeaders: [{ name: "Authorization", value: `Bearer ${requestId}` }] });
    respond(request);
  };
  observe("first");
  cancel.mockImplementationOnce(async (id) => {
    observe("second");
    await interruptDownload(id);
  });
  response = { success: false, channel: "local", deliveryNotSent: true };

  onFilename(downloadItem(129308), () => {});
  await Bun.sleep(0);

  expect(dispatched[0]).toMatchObject({ url, headers: { Authorization: "Bearer first" } });
  expect(browserDownload.mock.calls).toEqual([[{
    url, filename: "archive.zip", headers: [{ name: "Authorization", value: "Bearer first" }],
  }]]);
});

test.each(["filename", "created"] as const)(
  "%s listener leaves a service-worker download intact despite a same-URL network response",
  async (event) => {
    const { onFilename, onCreated } = await listenForDownloadEvents();
    const { rememberServiceWorkerScope } = await import("./sw-scopes");
    url = new URL(`/transfer-${seq}`, url).href;
    rememberServiceWorkerScope(url);
    observeGet("unrelated", { Authorization: "Bearer unrelated" });
    const item = downloadItem(135000 + seq);
    availableDownloads.set(item.id, item);
    const suggest = mock(() => {});

    if (event === "filename") onFilename(item, suggest);
    else onCreated(item);
    await Bun.sleep(event === "filename" ? 0 : 180);

    if (event === "filename") expect(suggest).toHaveBeenCalledTimes(1);
    expect(cancel).not.toHaveBeenCalled();
    expect(dispatched).toEqual([]);
  },
);

test.each(["filename", "created"] as const)("%s listener leaves a GET with real or hidden Cookie context intact", async (event) => {
  const { onFilename, onCreated } = await listenForDownloadEvents();
  if (event === "filename") observeGet("session", { Cookie: "session=private" }, "session=private");
  else {
    requestRecordCache.record("session", url, "GET", undefined, Date.now());
    requestRecordCache.recordHeaders("session", url, "GET", sentHeaders({}, "", true));
    requestRecordCache.recordResponse("session", url, "GET", responseTime, "application/zip", Date.now());
  }
  response = { success: false, channel: "local", deliveryNotSent: true };
  const item = downloadItem(136000 + seq);
  availableDownloads.set(item.id, item);
  const suggest = mock(() => {});

  if (event === "filename") onFilename(item, suggest);
  else onCreated(item);
  await Bun.sleep(event === "filename" ? 0 : 180);

  if (event === "filename") expect(suggest).toHaveBeenCalledTimes(1);
  expect(cancel).not.toHaveBeenCalled();
  expect(browserDownload).not.toHaveBeenCalled();
  expect(dispatched).toEqual([]);
});

test.each([
  ["filename", undefined],
  ["created", [{ name: "X-File-Token", binaryValue: [0xff] }]],
  ["menu", undefined],
  ["menu", [{ name: "Cookie" }]],
  ["menu", [{ name: "X-File-Token", binaryValue: [0xff] }]],
] as const)("%s keeps the browser download when sent headers are incomplete (%p)", async (event, headers) => {
  const { onFilename, onCreated } = await listenForDownloadEvents();
  vi.useFakeTimers();
  const { onSendHeaders, respond } = listenForRequests();
  const nav = { url, requestId: "opaque", method: "GET", type: "main_frame", tabId: 1, frameId: 0,
    parentFrameId: -1, timeStamp: responseTime - 1 } as const;
  // A repeat event with missing headers cannot inherit the previous snapshot.
  onSendHeaders({ ...nav, requestHeaders: [] });
  onSendHeaders({ ...nav, requestHeaders: headers?.map((header) =>
    "binaryValue" in header ? { ...header, binaryValue: [...header.binaryValue] } : header) });
  respond(nav);
  const item = downloadItem(event === "menu" ? 1 : 160000 + seq);
  availableDownloads.set(item.id, item);
  const outcome = event === "menu" ? linkCapture.capture({ url, referrer: "" }) : undefined;
  const suggest = mock(() => {});
  if (event === "created") onCreated(item);
  else onFilename(item, suggest);
  vi.advanceTimersByTime(150);
  await flushBrowserEvents();

  if (outcome) expect(await outcome).toBe(true);
  if (event !== "created") expect(suggest).toHaveBeenCalledTimes(1);
  expect(cancel).not.toHaveBeenCalled();
  expect(dispatched).toEqual([]);
  expect(erasedDownloads.has(item.id)).toBe(false);
});

test.each(["filename", "created"] as const)(
  "%s uses the matched response filename and source tab for independent same-URL responses",
  async (event) => {
    const { onFilename, onCreated } = await listenForDownloadEvents();
    vi.useFakeTimers();
    const { onSendHeaders, respond } = listenForRequests();
    const profiles = await getCachedProfiles();
    const source = `first-${seq}.example.net`;
    const other = `second-${seq}.example.net`;
    const getPage = spyOn(tabState, "getTabPageUrl").mockImplementation((tabId) =>
      `https://${tabId === 101 ? source : other}/page`);
    profiles[source] = { ...DEFAULT_SITE_PROFILE, saveDir: "/matched", updatedAt: 1 };
    profiles[other] = { ...DEFAULT_SITE_PROFILE, intercept: "never", saveDir: "/unrelated", updatedAt: 1 };
    const nav = { url, method: "GET", type: "main_frame", frameId: 0, parentFrameId: -1 } as const;
    try {
      for (const [tabId, requestId, delay] of [[101, "matched", 0], [102, "unrelated", 500]] as const) {
        const request = { ...nav, tabId, requestId, timeStamp: responseTime + delay - 1 };
        onSendHeaders({ ...request, requestHeaders: [] });
        respond(request, "application/zip", responseTime + delay, 200, [
          { name: "Content-Disposition", value: `attachment; filename="${requestId}.zip"` },
        ]);
      }
      const item = downloadItem(161000 + seq);
      availableDownloads.set(item.id, item);
      if (event === "created") onCreated(item);
      else onFilename(item, () => {});
      vi.advanceTimersByTime(150);
      await flushBrowserEvents();

      expect(dispatched).toEqual([expect.objectContaining({ url, filename: "matched.zip", saveDir: "/matched" })]);
    } finally {
      getPage.mockRestore();
      delete profiles[source];
      delete profiles[other];
    }
  },
);

test("a fallback cancellation that leaves the item active releases the filename without sending or erasing", async () => {
  const { onFilename, onCreated } = await listenForDownloadEvents();
  vi.useFakeTimers();
  observeGet("active", {});
  const item = downloadItem(162000 + seq);
  availableDownloads.set(item.id, item);
  cancel.mockResolvedValueOnce(undefined);
  onCreated(item);
  vi.advanceTimersByTime(150);
  await flushBrowserEvents();
  expect(cancel.mock.calls).toEqual([[item.id]]);

  const suggest = mock(() => {});
  onFilename(item, suggest);
  vi.advanceTimersByTime(1_000);
  await flushBrowserEvents();
  expect(suggest).toHaveBeenCalledTimes(1);
  expect(cancel.mock.calls).toEqual([[item.id]]);
  expect(dispatched).toEqual([]);
  expect(erasedDownloads.has(item.id)).toBe(false);
});

test.each(["filename", "created"] as const)(
  "a second %s item for the same response is canceled, but an independent GET is sent separately",
  async (event) => {
    const { onFilename, onCreated } = await listenForDownloadEvents();
    observeGet("first", { Authorization: "Bearer first" });
    const first = downloadItem(137000 + seq);
    const duplicate = downloadItem(138000 + seq);
    let releaseDuplicate!: () => void;
    cancel.mockImplementationOnce(interruptDownload).mockImplementationOnce(async () => {
      await new Promise<void>((resolve) => { releaseDuplicate = resolve; });
      availableDownloads.set(duplicate.id, { ...duplicate, state: "interrupted" });
    });
    onFilename(first, () => {});
    if (event === "filename") onFilename(duplicate, () => {});
    else onCreated(duplicate);
    await Bun.sleep(0);

    expect(dispatched).toEqual([]);
    expect(cancel.mock.calls).toEqual([[first.id], [duplicate.id]]);
    releaseDuplicate();
    await Bun.sleep(0);

    expect(dispatched.map((request) => request.headers?.Authorization)).toEqual(["Bearer first"]);
    const next = downloadItem(139000 + seq, url, undefined, responseTime + 501);
    observeGet("second", { Authorization: "Bearer second" }, "", responseTime + 500);
    onFilename(next, () => {});
    await Bun.sleep(0);

    expect(cancel.mock.calls).toEqual([[first.id], [duplicate.id], [next.id]]);
    expect(dispatched.map((request) => request.headers?.Authorization)).toEqual(["Bearer first", "Bearer second"]);
  },
);

test("cold filename decisions cancel sibling copies without blocking an independent same-URL GET", async () => {
  const { onFilename, onCreated } = await listenForDownloadEvents();
  const settingsCache = await import("./settings-cache");
  const settings = await settingsCache.getCachedSettings();
  const loaded = Promise.withResolvers<typeof settings>();
  const peek = spyOn(settingsCache, "peekCachedSettings").mockReturnValue(null);
  const load = spyOn(settingsCache, "getCachedSettings").mockReturnValue(loaded.promise);
  observeGet("shared-response", { Authorization: "Bearer shared" });
  observeGet("independent-response", { Authorization: "Bearer independent" }, "", responseTime + 500);
  const first = downloadItem(147000 + seq);
  const sibling = downloadItem(148000 + seq);
  const independent = downloadItem(149000 + seq, url, undefined, responseTime + 501);
  const filenamesResolved = Promise.withResolvers<void>();
  const finishSiblingCancel = Promise.withResolvers<void>();
  let resolved = 0;
  const resolveFilename = () => { if (++resolved === 2) filenamesResolved.resolve(); };
  const suggestFirst = mock(resolveFilename);
  const suggestSibling = mock(resolveFilename);
  cancel.mockImplementation(async (id) => {
    if (id !== independent.id) await filenamesResolved.promise;
    if (id === sibling.id) await finishSiblingCancel.promise;
    await interruptDownload(id);
  });

  try {
    for (const item of [first, sibling, independent]) onCreated(item);
    onFilename(first, suggestFirst);
    onFilename(sibling, suggestSibling);
    onFilename(independent, () => {});
    loaded.resolve(settings);
    await Bun.sleep(0);

    expect(suggestFirst).toHaveBeenCalledTimes(1);
    expect(suggestSibling).toHaveBeenCalledTimes(1);
    expect(cancel.mock.calls.map(([id]) => id).sort()).toEqual([first.id, sibling.id, independent.id]);
    expect(dispatched.map((request) => request.headers?.Authorization)).toEqual(["Bearer independent"]);

    finishSiblingCancel.resolve();
    await Bun.sleep(0);
    expect(dispatched.map((request) => request.headers?.Authorization)).toEqual(["Bearer independent", "Bearer shared"]);
  } finally {
    loaded.resolve(settings);
    filenamesResolved.resolve();
    finishSiblingCancel.resolve();
    cancel.mockImplementation(interruptDownload);
    load.mockRestore();
    peek.mockRestore();
  }
});

test("a duplicate that finishes before cancellation prevents automatic admission", async () => {
  const { onFilename, onCreated } = await listenForDownloadEvents();
  observeGet("first", {});
  const first = downloadItem(140000 + seq);
  const complete = { ...downloadItem(141000 + seq), state: "complete" as const };
  onFilename(first, () => {});
  onCreated(complete);
  await Bun.sleep(0);

  expect(cancel.mock.calls).toEqual([[first.id]]);
  expect(dispatched).toEqual([]);
  expect(browserDownload).not.toHaveBeenCalled();
});

test.each(["interrupted", "complete", "in_progress"] as const)(
  "onCreated enrolls an already-observed sibling before admission, including when it is now %s",
  async (state) => {
    const { onCreated } = await listenForDownloadEvents();
    vi.useFakeTimers();
    observeGet("same-response", { Authorization: "Bearer original" });
    const first = downloadItem(142000 + seq);
    const sibling = downloadItem(143000 + seq);
    availableDownloads.set(first.id, first);
    const firstCanceled = Promise.withResolvers<void>();
    const releaseSibling = Promise.withResolvers<void>();
    const delayedLookup = Promise.withResolvers<Browser.downloads.DownloadItem[]>();
    let siblingCancelStarted = false;
    // The second item's own fallback timer cannot make progress. The owner
    // must enroll it from the two earlier onCreated observations.
    search.mockImplementation((query) =>
      query.id === sibling.id && !siblingCancelStarted ? delayedLookup.promise : searchAvailableDownloads(query));
    cancel.mockImplementationOnce(async (id) => {
      availableDownloads.set(id, { ...first, state: "interrupted" });
      firstCanceled.resolve();
    }).mockImplementationOnce(async (id) => {
      siblingCancelStarted = true;
      await releaseSibling.promise;
      availableDownloads.set(id, { ...sibling, state });
    });
    try {
      onCreated(first);
      onCreated(sibling);
      vi.advanceTimersByTime(150);
      await firstCanceled.promise;
      await flushBrowserEvents();

      expect(cancel.mock.calls).toEqual([[first.id], [sibling.id]]);
      expect(dispatched).toEqual([]);
      releaseSibling.resolve();
      await flushBrowserEvents();
      vi.advanceTimersByTime(1_000);
      await flushBrowserEvents();

      expect(dispatched.map((request) => request.url)).toEqual(state === "interrupted" ? [url] : []);
      expect(erasedDownloads.has(sibling.id)).toBe(state === "interrupted");
      expect(browserDownload).not.toHaveBeenCalled();
    } finally {
      releaseSibling.resolve();
      delayedLookup.resolve([]);
      search.mockImplementation(searchAvailableDownloads);
    }
  },
);

test("a prior onCreated observation of an independent same-URL GET does not join a takeover", async () => {
  const { onFilename, onCreated } = await listenForDownloadEvents();
  observeGet("first", { Authorization: "Bearer first" });
  observeGet("next", { Authorization: "Bearer next" }, "", responseTime + 500);
  const first = downloadItem(144000 + seq);
  const next = downloadItem(145000 + seq, url, undefined, responseTime + 501);
  onCreated(first);
  onCreated(next);
  onFilename(first, () => {});
  await Bun.sleep(0);

  expect(cancel.mock.calls).toEqual([[first.id]]);
  expect(dispatched.map((request) => request.headers?.Authorization)).toEqual(["Bearer first"]);

  onFilename(next, () => {});
  await Bun.sleep(0);
  expect(cancel.mock.calls).toEqual([[first.id], [next.id]]);
  expect(dispatched.map((request) => request.headers?.Authorization)).toEqual(["Bearer first", "Bearer next"]);
});

test.each(["filename", "created"] as const)(
  "%s listener does not use an unrelated 200 for a same-URL request with unavailable response evidence",
  async (event) => {
    const { onFilename, onCreated } = await listenForDownloadEvents();
    const { onSendHeaders, respond } = listenForRequests();
    const nav = { url, method: "GET", type: "main_frame", tabId: 1, frameId: 0,
      parentFrameId: -1, timeStamp: responseTime - 1 } as const;
    const unrelated = { ...nav, requestId: "successful" };
    onSendHeaders({ ...unrelated, requestHeaders: [{ name: "Authorization", value: "Bearer unrelated" }] });
    respond(unrelated);
    const revalidated = { ...nav, requestId: "revalidated" };
    onSendHeaders({ ...revalidated, requestHeaders: [] });
    respond(revalidated, "application/zip", responseTime, 304);
    const item = downloadItem(146000 + seq);
    availableDownloads.set(item.id, item);
    const suggest = mock(() => {});
    if (event === "filename") onFilename(item, suggest);
    else onCreated(item);
    await Bun.sleep(event === "filename" ? 0 : 180);

    if (event === "filename") expect(suggest).toHaveBeenCalledTimes(1);
    expect(cancel).not.toHaveBeenCalled();
    expect(dispatched).toEqual([]);
  },
);

test("Chromium leaves an ambiguous same-URL POST and GET in the browser without guessing which to archive", async () => {
  const onFilename = await listenForFilenames();
  const { onBeforeRequest, onSendHeaders, respond } = listenForRequests();
  const navigation = { url, type: "main_frame", tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  const post = { ...navigation, method: "POST", requestId: "post" };
  onBeforeRequest({ ...post, requestBody: { formData: { id: ["42"] } } });
  onSendHeaders({ ...post, requestHeaders: [{ name: "Content-Type", value: "application/x-www-form-urlencoded" }] });
  const get = { ...navigation, method: "GET", requestId: "get" };
  onBeforeRequest(get);
  onSendHeaders({ ...get, requestHeaders: [{ name: "Authorization", value: "Bearer get" }] });
  respond(post);
  respond(get);
  const suggest = mock(() => {});
  const item = downloadItem(129309);
  availableDownloads.set(item.id, item);
  const start = observeBrowserHandoff();
  try {
    onFilename(item, suggest);
    await Bun.sleep(0);

    expect(suggest).toHaveBeenCalledTimes(1);
    expect(cancel).not.toHaveBeenCalled();
    expect(dispatched).toEqual([]);
    expect(start).not.toHaveBeenCalled();
  } finally {
    start.mockRestore();
  }
});

test("a completed validation page stops obscuring a same-URL POST attachment", async () => {
  const onFilename = await listenForFilenames();
  const { onBeforeRequest, onSendHeaders, onCompleted, respond } = listenForRequests();
  const nav = { url, method: "POST", type: "main_frame", tabId: 1,
    frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  const invalid = { ...nav, requestId: "invalid" };
  const corrected = { ...nav, requestId: "corrected" };
  for (const request of [invalid, corrected]) {
    onBeforeRequest(request);
    onSendHeaders({ ...request, requestHeaders: [] });
    respond(request, "text/html");
  }
  const html = { name: "Content-Type", value: "text/html; charset=utf-8" };
  onCompleted({ ...invalid, statusCode: 200, statusLine: "HTTP/1.1 200 OK",
    fromCache: false, responseHeaders: [html, { name: "Content-Disposition", value: 'inline; filename="error.html"' }] });
  onCompleted({ ...corrected, statusCode: 200, statusLine: "HTTP/1.1 200 OK", fromCache: false,
    responseHeaders: [html, { name: "Content-Disposition", value: 'attachment; filename="report.html"' }] });
  const item = { ...downloadItem(129901), filename: "report.html", mime: "text/html" };
  availableDownloads.set(item.id, item);
  const start = observeBrowserHandoff();
  try {
    onFilename(item, () => {});
    await Bun.sleep(0);
    expect(start.mock.calls.map(([payload]) => [payload.url, payload.requestMethod])).toEqual([[url, "POST"]]);
    expect(cancel).not.toHaveBeenCalled();
    expect(dispatched).toEqual([]);
  } finally {
    start.mockRestore();
  }
});

test("completion does not discard a GET whose browser download contains HTML without attachment headers", async () => {
  const onFilename = await listenForFilenames();
  const { onSendHeaders, onCompleted, respond } = listenForRequests();
  const nav = { url, requestId: "download-link", method: "GET", type: "main_frame",
    tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  onSendHeaders({ ...nav, requestHeaders: [{ name: "Sec-Fetch-Dest", value: "empty" }] });
  respond(nav, "text/html");
  onCompleted({ ...nav, statusCode: 200, statusLine: "HTTP/1.1 200 OK", fromCache: false,
    responseHeaders: [{ name: "Content-Type", value: "text/html" }] });
  const item = { ...downloadItem(129902), filename: "report.html", mime: "text/html" };
  onFilename(item, () => {});
  await Bun.sleep(0);
  expect(cancel.mock.calls).toEqual([[item.id]]);
  expect(dispatched.map((request) => request.url)).toEqual([url]);
});

test("a default-channel menu link is handed off even when a header rule supplies Referer", async () => {
  const onFilename = await listenForFilenames();
  const { getEngine } = await import("./rules-store");
  const referrer = "https://oa.example.com/source";
  const headers = spyOn(getEngine(), "requestHeaders").mockImplementation(() => ({ Referer: referrer }));
  try {
    const claimed = linkCapture.capture({ url, referrer });
    const { onBeforeRequest, onSendHeaders, respond } = listenForRequests();
    const probe = { url, requestId: "menu-probe", method: "GET", type: "main_frame", tabId: 1,
      frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
    onBeforeRequest(probe);
    onSendHeaders({ ...probe, requestHeaders: [] });
    respond(probe);
    onFilename(downloadItem(1), () => {});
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

test("Chromium archives the original POST stream once without canceling or resubmitting it", async () => {
  const onFilename = await listenForFilenames();
  const { onBeforeRequest, onSendHeaders, respond } = listenForRequests();
  const nav = { url, requestId: "post", method: "POST", type: "main_frame", tabId: 1,
    frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  onBeforeRequest({ ...nav, requestBody: { raw: [{ bytes: new ArrayBuffer(1) }, { bytes: new ArrayBuffer(2) }] } });
  onSendHeaders({ ...nav, requestHeaders: [
    { name: "Content-Type", value: "multipart/form-data; boundary=example" },
  ] });
  respond(nav);
  const item = downloadItem(129303);
  const duplicate = downloadItem(129304);
  availableDownloads.set(item.id, item);
  availableDownloads.set(duplicate.id, duplicate);
  const suggest = mock(() => {});
  const start = observeBrowserHandoff();
  try {
    onFilename(item, suggest);
    onFilename(duplicate, suggest);
    await Bun.sleep(0);

    expect(suggest).toHaveBeenCalledTimes(2);
    expect(cancel).not.toHaveBeenCalled();
    expect(dispatched).toEqual([]);
    expect(browserDownload).not.toHaveBeenCalled();
    expect(start.mock.calls.map(([payload]) => [payload.url, payload.requestMethod])).toEqual([[url, "POST"]]);
    expect(sawNetworkRequest(url)).toBe(false);
  } finally {
    start.mockRestore();
  }
});

test.each([307, 308])("Chromium archives the final POST stream after a %i redirect", async (statusCode) => {
  const onFilename = await listenForFilenames();
  const { onBeforeRequest, onBeforeRedirect, onSendHeaders, respond } = listenForRequests();
  const source = new URL("/start", url).href;
  const nav = { method: "POST", type: "main_frame", tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  onBeforeRequest({ ...nav, url: source, requestId: "first" });
  onBeforeRequest({ ...nav, url: source, requestId: "second", requestBody: { formData: { id: ["second"] } } });
  const second = { ...nav, url: source, requestId: "second" };
  onSendHeaders({ ...second, requestHeaders: [] });
  respond(second, "text/html");
  onBeforeRedirect({
    ...nav, url: source, redirectUrl: url, requestId: "first",
    statusCode, statusLine: `HTTP/1.1 ${statusCode} Redirect`, fromCache: false,
  });
  onBeforeRequest({ ...nav, url, requestId: "first" });
  onSendHeaders({ ...nav, url, requestId: "first", requestHeaders: [] });
  respond({ ...nav, url, requestId: "first" });

  const item = downloadItem(129400 + seq, source, url);
  availableDownloads.set(item.id, item);
  const start = observeBrowserHandoff();
  try {
    onFilename(item, () => {});
    await Bun.sleep(0);

    expect(cancel).not.toHaveBeenCalled();
    expect(dispatched).toEqual([]);
    expect(start.mock.calls.map(([payload]) => [payload.url, payload.requestMethod])).toEqual([[url, "POST"]]);
  } finally {
    start.mockRestore();
  }
});

test.each(["blob:https://oa.example.com/archive", "data:application/zip;base64,YQ=="])(
  "Chromium archives a fresh %s download but not a history notification",
  async (localUrl) => {
    const { onFilename, onCreated } = await listenForDownloadEvents();
    const item = downloadItem(129500 + seq, localUrl);
    const history = { ...downloadItem(129600 + seq, localUrl), state: "complete" as const,
      endTime: new Date(Date.now() - 86_400_000).toISOString() };
    availableDownloads.set(item.id, item);
    const suggest = mock(() => {});
    const start = observeBrowserHandoff();
    try {
      onCreated(history);
      onFilename(history, suggest);
      onFilename(item, suggest);
      await Bun.sleep(150);

      expect(suggest).toHaveBeenCalledTimes(2);
      expect(cancel).not.toHaveBeenCalled();
      expect(search.mock.calls).toEqual([[{ id: item.id }]]);
      expect(start.mock.calls.map(([payload]) => payload.url)).toEqual([localUrl]);
    } finally {
      start.mockRestore();
    }
  },
);

test.each(["blob:https://oa.example.com/export", "data:application/zip;base64,YQ=="])(
  "disabling automatic archive leaves the selected path and history intact for %s",
  async (localUrl) => {
    const { onFilename, onCreated } = await listenForDownloadEvents();
    (await getCachedSettings()).archiveBlobDataDownloads = false;
    vi.useFakeTimers();
    const item = { ...downloadItem(145600 + seq, localUrl), filename: "/Users/test/Desktop/custom/export.zip" };
    availableDownloads.set(item.id, item);
    const suggest = mock(() => {});
    const start = observeBrowserHandoff();
    try {
      onFilename(item, suggest);
      await flushBrowserEvents();
      const completed = { ...item, state: "complete" as const, exists: true };
      availableDownloads.set(item.id, completed);
      onCreated(completed);
      vi.advanceTimersByTime(150);
      await flushBrowserEvents();

      expect(suggest.mock.calls).toEqual([[]]);
      expect(start).not.toHaveBeenCalled();
      expect(cancel).not.toHaveBeenCalled();
      expect(erasedDownloads.has(item.id)).toBe(false);
      expect(dispatched).toEqual([]);
    } finally {
      start.mockRestore();
    }
  },
);

test.each([true, false])(
  "a local download refused before archive is re-enabled stays in the browser (onCreated first: %s)",
  async (createdFirst) => {
    const { onFilename, onCreated } = await listenForDownloadEvents();
    const settings = await getCachedSettings();
    vi.useFakeTimers();
    const item = downloadItem(1456100 + seq, `blob:https://oa.example.com/disabled-${seq}`);
    availableDownloads.set(item.id, item);
    const suggest = mock(() => {});
    const start = observeBrowserHandoff();
    try {
      if (createdFirst) onCreated(item);
      settings.archiveBlobDataDownloads = false;
      onFilename(item, suggest);
      await flushBrowserEvents();
      settings.archiveBlobDataDownloads = true;
      if (!createdFirst) onCreated(item);
      availableDownloads.set(item.id, { ...item, state: "complete", exists: true });
      emitDownloadChanged(item.id, { state: { previous: "in_progress", current: "complete" } });
      vi.advanceTimersByTime(150);
      await flushBrowserEvents();

      expect(suggest.mock.calls).toEqual([[]]);
      expect(start).not.toHaveBeenCalled();
      expect(cancel).not.toHaveBeenCalled();
      expect(erasedDownloads.has(item.id)).toBe(false);
    } finally {
      start.mockRestore();
    }
  },
);

test.each([
  ["confirmation", false], ["start", false], ["active", false],
  ["confirmation", true], ["start", true], ["active", true],
] as const)(
  "disabling blob archive during %s preserves the browser file and history (notice before RPC settles: %s)",
  async (stage, noticeBeforeRpcSettles) => {
    const onFilename = await listenForFilenames();
    const settings = await getCachedSettings();
    vi.useFakeTimers();
    const path = "/Users/test/Desktop/custom/export.zip";
    const item = {
      ...downloadItem(1456200 + seq, `data:application/zip;base64,YQ==#${seq}`),
      filename: stage === "confirmation" ? "" : path,
    };
    const taskId = `archive-${seq}`;
    const started = { success: true, data: { taskId } };
    const pendingStart = Promise.withResolvers<typeof started>();
    const start = spyOn(nativeMessaging, "nmhBrowserDownloadStart")
      .mockReturnValue(stage === "start" ? pendingStart.promise : Promise.resolve(started));
    const complete = spyOn(nativeMessaging, "nmhBrowserDownloadComplete").mockResolvedValue({ success: true });
    const fail = spyOn(nativeMessaging, "nmhBrowserDownloadFail").mockResolvedValue({ success: true });
    availableDownloads.set(item.id, item);
    const suggest = mock(() => {});
    try {
      onFilename(item, suggest);
      await flushBrowserEvents();
      expect(start.mock.calls).toHaveLength(stage === "confirmation" ? 0 : 1);
      expect(suggest.mock.calls).toEqual([[]]);
      expect(isHandoffOwnedDownload(item.id)).toBe(true);

      settings.archiveBlobDataDownloads = false;
      availableDownloads.set(item.id, { ...item, filename: path, state: "complete", exists: true });
      emitDownloadChanged(item.id, {
        filename: { previous: item.filename, current: path },
        state: { previous: "in_progress", current: "complete" },
      });
      if (noticeBeforeRpcSettles) {
        // Browser completion may be delivered before the desktop start/fail RPC returns.
        expect(isHandoffOwnedDownload(item.id)).toBe(false);
        settings.archiveBlobDataDownloads = true;
        expect(isHandoffOwnedDownload(item.id)).toBe(false);
      }
      if (stage === "start") pendingStart.resolve(started);
      await flushBrowserEvents();

      expect(start.mock.calls).toHaveLength(stage === "confirmation" ? 0 : 1);
      expect(fail.mock.calls).toEqual(stage === "confirmation" ? [] : [[{
        taskId, error: "USER_CANCELED", canceled: true,
      }]]);
      expect(complete).not.toHaveBeenCalled();
      expect(cancel).not.toHaveBeenCalled();
      expect(erasedDownloads.has(item.id)).toBe(false);
      expect(isHandoffOwnedDownload(item.id)).toBe(false);
    } finally {
      pendingStart.resolve(started);
      start.mockRestore();
      complete.mockRestore();
      fail.mockRestore();
    }
  },
);

test("an already dispatched archive completion retains desktop notice ownership", async () => {
  const onFilename = await listenForFilenames();
  const settings = await getCachedSettings();
  vi.useFakeTimers();
  const item = downloadItem(1456250 + seq, `blob:https://oa.example.com/committing-${seq}`);
  const taskId = `archive-committing-${seq}`;
  availableDownloads.set(item.id, item);
  const start = spyOn(nativeMessaging, "nmhBrowserDownloadStart")
    .mockResolvedValue({ success: true, data: { taskId } });
  const completed = Promise.withResolvers<{ success: boolean }>();
  const complete = spyOn(nativeMessaging, "nmhBrowserDownloadComplete").mockReturnValue(completed.promise);
  const fail = spyOn(nativeMessaging, "nmhBrowserDownloadFail").mockResolvedValue({ success: true });
  try {
    onFilename(item, () => {});
    await flushBrowserEvents();
    availableDownloads.set(item.id, { ...item, state: "complete", exists: true });
    emitDownloadChanged(item.id, { state: { previous: "in_progress", current: "complete" } });
    await flushBrowserEvents();
    expect(complete.mock.calls.map(([payload]) => payload.taskId)).toEqual([taskId]);

    settings.archiveBlobDataDownloads = false;
    expect(isHandoffOwnedDownload(item.id)).toBe(true);
    completed.resolve({ success: true });
    await flushBrowserEvents();
    expect(fail).not.toHaveBeenCalled();
    expect(erasedDownloads.has(item.id)).toBe(true);
    expect(isHandoffOwnedDownload(item.id)).toBe(true);
    vi.advanceTimersByTime(15_000);
  } finally {
    completed.resolve({ success: true });
    start.mockRestore();
    complete.mockRestore();
    fail.mockRestore();
  }
});

test("disabling blob archive does not cancel a running POST archive", async () => {
  const onFilename = await listenForFilenames();
  const { onSendHeaders, respond } = listenForRequests();
  const request = { url, requestId: "post", method: "POST", type: "main_frame",
    tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  onSendHeaders({ ...request, requestHeaders: [] });
  respond(request);
  vi.useFakeTimers();
  const item = downloadItem(1456300 + seq);
  const taskId = `post-archive-${seq}`;
  availableDownloads.set(item.id, item);
  const start = spyOn(nativeMessaging, "nmhBrowserDownloadStart")
    .mockResolvedValue({ success: true, data: { taskId } });
  const complete = spyOn(nativeMessaging, "nmhBrowserDownloadComplete").mockResolvedValue({ success: true });
  const fail = spyOn(nativeMessaging, "nmhBrowserDownloadFail").mockResolvedValue({ success: true });
  try {
    onFilename(item, () => {});
    await flushBrowserEvents();
    expect(start.mock.calls.map(([payload]) => payload.requestMethod)).toEqual(["POST"]);
    (await getCachedSettings()).archiveBlobDataDownloads = false;
    expect(isHandoffOwnedDownload(item.id)).toBe(true);
    availableDownloads.set(item.id, { ...item, state: "complete", exists: true });
    emitDownloadChanged(item.id, { state: { previous: "in_progress", current: "complete" } });
    await flushBrowserEvents();

    expect(complete.mock.calls.map(([payload]) => payload.taskId)).toEqual([taskId]);
    expect(fail).not.toHaveBeenCalled();
    expect(erasedDownloads.has(item.id)).toBe(true);
    expect(cancel).not.toHaveBeenCalled();
    vi.advanceTimersByTime(15_000);
  } finally {
    start.mockRestore();
    complete.mockRestore();
    fail.mockRestore();
  }
});

test("keeping browser UI and disabling blob archive still intercepts eligible GET downloads", async () => {
  const onFilename = await listenForFilenames();
  Object.assign(await getCachedSettings(), { archiveBlobDataDownloads: false, keepBrowserDownloadUi: true });
  observeGet("download", {});
  const item = downloadItem(147600 + seq);
  availableDownloads.set(item.id, item);
  onFilename(item, () => {});
  await flushBrowserEvents();
  expect(cancel.mock.calls).toEqual([[item.id]]);
  expect(dispatched.map((request) => request.url)).toEqual([url]);
});

test("onCreated still archives a freshly completed POST with blob/data archive disabled", async () => {
  const { onCreated } = await listenForDownloadEvents();
  (await getCachedSettings()).archiveBlobDataDownloads = false;
  const { onSendHeaders, respond } = listenForRequests();
  const request = { url, requestId: "post", method: "POST", type: "main_frame",
    tabId: 1, frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  onSendHeaders({ ...request, requestHeaders: [] });
  respond(request);
  const item = { ...downloadItem(129700 + seq), state: "complete" as const, exists: true };
  availableDownloads.set(item.id, item);
  const start = observeBrowserHandoff();
  try {
    onCreated(item);
    await Bun.sleep(180);

    expect(cancel).not.toHaveBeenCalled();
    expect(browserDownload).not.toHaveBeenCalled();
    expect(dispatched).toEqual([]);
    expect(start.mock.calls.map(([payload]) => [payload.url, payload.requestMethod])).toEqual([[url, "POST"]]);
  } finally {
    start.mockRestore();
  }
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
      const input = { url, origin, filename: "archive.zip", capturedRequest: origin ? capturedGet("public") : undefined };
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

test("native capture waits for a 13s receipt and two 10s dispatches without replaying either request", async () => {
  vi.useFakeTimers();
  try {
    for (const delays of [[13_000], [10_000, 10_000]]) {
      nativeDownloadUrls.length = 0;
      const items = delays.map((_, index) => ({ url: `${url}&part=${index}` }));
      const held: NonNullable<typeof heldNativeDownload> = { url: items[0].url };
      heldNativeDownload = held;
      const result = items.length === 1
        ? nativeMessaging.nmhSendDownloadRequest(items[0])
        : nativeMessaging.nmhSendBatchDownloadRequest(items);
      for (const delay of delays) {
        vi.advanceTimersByTime(delay);
        await flushBrowserEvents();
      }
      const data = { dispatchedCount: items.length, taskIds: items.map((_, index) => `created-${index}`) };
      held.reply!(data);
      expect(await result).toMatchObject({ success: true, data });
      expect(nativeDownloadUrls).toEqual([items[0].url]);
    }
  } finally {
    heldNativeDownload = undefined;
  }
});

test("an uncertain automatic reply can refresh routes without disconnecting another admission", async () => {
  const settings = await getCachedSettings();
  settings.remoteMode = "off";
  sendDownloadRequest.mockImplementation(sendViaLiveRoutes);
  checkFluxDownAvailableWithRetry.mockImplementation(probeLiveRoutes);
  const held = { url: `${url}&in-flight`, reply: undefined as (() => void) | undefined };
  heldNativeDownload = held;
  nativeDownloadReply = { message: "admission uncertain", data: { deliveryStatus: "uncertain" } };
  const pending = sendToFluxDown({ url: held.url, channel: "local" });
  try {
    await Bun.sleep(0);
    expect(typeof held.reply).toBe("function");
    expect(await sendToFluxDown({ url, origin: "intercept" })).toMatchObject({ deliveryUncertain: true });
    held.reply!();

    expect(await pending).toMatchObject({ success: true, channel: "local" });
    expect(browserDownload).not.toHaveBeenCalled();
  } finally {
    held.reply?.();
    heldNativeDownload = undefined;
    nativeDownloadReply = undefined;
  }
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
    nativeDownloadReply = { message: "app_not_reached" };
    expect(await sendViaLiveRoutes(request)).toMatchObject({ success: true, channel: "remote" });

    nativeDownloadReply = { message };
    expect(await sendViaLiveRoutes(request)).toMatchObject({ success: false, channel: "local" });

    nativeDownloadReply = { message: "app_not_reached", data: { deliveryStatus: "uncertain" } };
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

test.each(["queue_full", "capture_not_admitted"])("HTTP %s refusal restores a public browser download once", async (code) => {
  const remote = spyOn(globalThis, "fetch").mockImplementation(async (target, init) => {
    if (target !== `${remoteUrl}/download`) throw new Error(`Unexpected fetch: ${target}`);
    expect(init?.redirect).toBe("error");
    return Response.json({ success: false, code }, { status: 503 });
  });
  nativeDownloadReply = { message: "app_not_reached" };
  sendDownloadRequest.mockImplementation(sendViaLiveRoutes);
  try {
    expect(await sendToFluxDown({ url, origin: "intercept", capturedRequest: capturedGet("public") })).toMatchObject({
      success: false, channel: "remote",
    });
    expect(browserDownload.mock.calls).toEqual([[{ url }]]);
  } finally {
    nativeDownloadReply = undefined;
    remote.mockRestore();
  }
});

test("a failed local retry probe routes only the next automatic capture straight to the healthy fallback", async () => {
  const remoteAdmissions: { url: string; redirect?: RequestRedirect }[] = [];
  const remote = spyOn(globalThis, "fetch").mockImplementation(async (target, init) => {
    if (target === `${remoteUrl}/ping`) return Response.json({ app: "fluxdown" });
    if (target === `${remoteUrl}/download`) {
      remoteAdmissions.push({ url: JSON.parse(String(init?.body)).url, redirect: init?.redirect });
      return Response.json({ success: true });
    }
    throw new Error(`Unexpected fetch: ${target}`);
  });
  sendDownloadRequest.mockImplementation(sendViaLiveRoutes);
  checkFluxDownAvailableWithRetry.mockImplementation(probeLiveRoutes);
  nativeDownloadUrls.length = 0;
  try {
    const first = url;
    const next = `${url}&next`;
    const explicit = `${url}&explicit`;
    expect(await sendToFluxDown({ url: first, origin: "intercept", capturedRequest: capturedGet("first", {}, "", first) })).toMatchObject({
      success: false, channel: "local", deliveryUncertain: true,
    });
    expect(isAppKnownDown()).toBe(false);
    expect(await sendToFluxDown({ url: next, origin: "intercept", capturedRequest: capturedGet("next", {}, "", next) })).toMatchObject({
      success: true, channel: "remote",
    });
    expect(await sendToFluxDown({ url: explicit, channel: "local" })).toMatchObject({
      success: false, channel: "local", deliveryUncertain: true,
    });
    expect(nativeDownloadUrls).toEqual([first, explicit]);
    expect(remoteAdmissions).toEqual([{ url: next, redirect: "error" }]);
    expect(browserDownload).not.toHaveBeenCalled();
  } finally {
    remote.mockRestore();
    (await getCachedSettings()).remoteMode = "off";
    await probeLiveRoutes();
  }
});

test("a remote redirect cannot replay an automatic admission or trigger a browser retry", async () => {
  let admissions = 0;
  let redirected = 0;
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      const { pathname } = new URL(request.url);
      if (pathname === "/download") {
        admissions++;
        return new Response(null, { status: 307, headers: { Location: "/redirected" } });
      }
      if (pathname === "/redirected") {
        redirected++;
        return Response.json({ success: true });
      }
      return new Response(null, { status: 404 });
    },
  });
  try {
    const settings = await getCachedSettings();
    const endpoint = server.url.origin;
    Object.assign(settings, {
      remoteMode: "always",
      remoteUrl: endpoint,
      remoteVerified: new Bun.CryptoHasher("sha256")
        .update(JSON.stringify([endpoint, remoteToken])).digest("hex"),
    });
    sendDownloadRequest.mockImplementation(sendViaLiveRoutes);
    nativeDownloadUrls.length = 0;

    expect(await sendToFluxDown({ url, origin: "intercept", capturedRequest: capturedGet("remote") })).toMatchObject({
      success: false, channel: "remote", deliveryUncertain: true,
    });
    expect(admissions).toBe(1);
    expect(redirected).toBe(0);
    expect(nativeDownloadUrls).toEqual([]);
    expect(browserDownload).not.toHaveBeenCalled();
  } finally {
    await server.stop(true);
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
  const contexts = ([
    [auth, { Authorization: "Bearer session" }, ""],
    [referrer, { Referer: "https://oa.example.com/export" }, ""],
    [cookie, {}, "session=abc"],
    [capturedUA, { "User-Agent": "Captured agent" }, ""],
    [plain, { "User-Agent": navigator.userAgent, "Sec-Fetch-Mode": "navigate" }, ""],
  ] as const).map(([target, headers, cookies]) => ({
    url: target,
    capturedRequest: capturedGet(target, headers, cookies, target),
  }));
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

test("a magnet still opens the configured FluxDown protocol during NMH cooldown", async () => {
  const { downloadInterceptedMagnet } = await import("./downloads");
  const { browser } = await import("wxt/browser");
  const magnet = "magnet:?xt=urn:btih:0000000000000000000000000000000000000003&dn=archive";
  const settings = await getCachedSettings();
  settings.enableFluxdownProtocol = true;
  const navigate = spyOn(browser.tabs, "create").mockResolvedValue({} as Browser.tabs.Tab);
  markAppDown();
  try {
    expect(await downloadInterceptedMagnet(magnet, url, undefined)).toMatchObject({ success: true, channel: "local" });
    expect(navigate.mock.calls).toEqual([[
      { url: `fluxdown://download?${new URLSearchParams({ url: magnet, filename: "archive" })}`, active: true },
    ]]);
    expect(dispatched).toEqual([]);
    expect(isAppKnownDown()).toBe(true);
  } finally {
    markAppUp();
    navigate.mockRestore();
  }
});

test("智能接管导出的 M3U 歌单时保留原文件和长度，不声明下载媒体", async () => {
  const { DEFAULT_SETTINGS } = await import("@/utils/settings");
  Object.assign(await getCachedSettings(), DEFAULT_SETTINGS);
  const onFilename = await listenForFilenames();
  url = "https://radio.example/export?id=123";
  const mime = "audio/x-mpegurl";
  const item = { ...downloadItem(18200), filename: "stations.m3u", mime, fileSize: 20487 };
  capturedGet("radio");
  requestRecordCache.recordResponse("radio", url, "GET", responseTime, mime, Date.now());
  onFilename(item, () => {});
  await Bun.sleep(0);

  expect(cancel.mock.calls).toEqual([[item.id]]);
  expect(dispatched).toHaveLength(1);
  expect(dispatched[0]).toMatchObject({ url, filename: item.filename, mimeType: mime, fileSize: item.fileSize });
  expect(dispatched[0].hlsHint).toBeUndefined();
});

test("路径上的 HLS 后缀保留免探测标记，查询参数中的文件名不改变意图", async () => {
  const mimeType = "application/vnd.apple.mpegurl";
  const stream = "https://cdn.example/list.M3U8?sign=a%2Fb";
  const file = "https://radio.example/export?name=list.m3u8";
  for (const url of [stream, file]) await sendToFluxDown({ url, mimeType, fileSize: 20487 });
  expect(dispatched[0]).toMatchObject({ url: stream, hlsHint: true, fileSize: -1 });
  expect(dispatched[1]).toMatchObject({ url: file, mimeType, fileSize: 20487 });
  expect(dispatched[1].hlsHint).toBeUndefined();
});

describe("HLS 清单的浏览器请求上下文", () => {
  const tabId = 18301;
  const page = "https://site.example/watch";
  const target = "https://cdn.example/encfile?sign=a%2Fb&cb=1";
  const frame = { tabId, frameId: 7, documentId: "watch" };
  const mime = "application/octet-stream";

  async function setup() {
    const { installSniff, playlistContext } = await import("./sniff");
    const { normalizeHlsPlaylist, parseHlsResponse } = await import("@/utils/hls-playlist");
    const text = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nseg.ts\n#EXT-X-ENDLIST\n";
    const playlist = normalizeHlsPlaylist(parseHlsResponse(text, target, mime))!;
    (await getCachedSettings()).resourceSniffing = true;
    tabState.syncTabPageUrl(tabId, page, "document");
    listenForRequests();
    installSniff();
    const send = addSendHeaders.mock.calls[0][0];
    const receive = addHeadersReceived.mock.calls.at(-1)![0];
    let id = 0;
    function start(token: string, scope = frame, url = target, requestId = String(++id)) {
      const req = { ...scope, url, requestId, type: "xmlhttprequest", method: "GET", timeStamp: Date.now() };
      const requestHeaders = token ? [
        { name: "Cookie", value: `session=${token}` }, { name: "X-Playback", value: token },
        { name: "Authorization", value: `Bearer ${token}` }, { name: "Range", value: "bytes=0-4" },
      ] : [];
      send({ ...req, requestHeaders } as Parameters<SendHeaders>[0]);
      return (statusCode = 200, contentType = mime, size = 20487) => receive({
        ...req, statusCode, responseHeaders: [
          { name: "Content-Type", value: contentType }, { name: "Content-Length", value: String(size) },
        ],
      } as Parameters<HeadersReceived>[0]);
    }
    function body(scope = frame, via: "fetch" | "xhr" = "fetch") {
      tabState.addHlsPlaylist(scope.tabId, target, playlist, page, via, playlistContext(target, scope));
      return tabState.getResources(scope.tabId).find((r) => r.url === target)!;
    }
    return { start, body, ...await import("./downloads") };
  }

  afterEach(() => tabState.removeTab(tabId));

  test("同站换页后只由新请求替换预取清单，面板与投递切回 MP4 直链", async () => {
    const { start, body, downloadCandidate, downloadResources } = await setup();
    const { buildTabView } = await import("./tab-view");
    const { allRows } = await import("./view-model");
    start("playlist")();
    const { id } = body();
    const late = start("late");
    tabState.syncTabPageUrl(tabId, page + "/next", "push");
    late(200, "video/mp4");
    expect(tabState.getResources(tabId)[0]).toMatchObject({ carried: true, cookies: "session=playlist" });
    start("current")(206, "video/mp4", 8_200_000);
    const [row] = allRows(await buildTabView(tabId, { withHandoff: false }));
    expect(row.candidate.source).toBe("direct");
    await downloadCandidate(tabId, row.candidate.id, undefined, "local");
    await downloadResources(tabId, [id], "local");
    expect(dispatched).toHaveLength(2);
    for (const item of dispatched) {
      expect(item).toMatchObject({ url: target, cookies: "session=current", fileSize: 8_200_000, mimeType: "video/mp4" });
      expect(item.hlsHint).toBeUndefined();
    }
  });

  test("跨源重定向的清单只使用最终签名地址和对应请求的认证信息", async () => {
    const { start, body, downloadResources } = await setup();
    const source = "https://site.example/playlist";
    start("initial", frame, source, "redirect")(302, "application/vnd.apple.mpegurl");
    expect(tabState.getResources(tabId)).toHaveLength(0);
    start("final", frame, target, "redirect")();

    const resource = body();
    expect(resource).toMatchObject({ url: target, headers: { Authorization: "Bearer final" } });
    await downloadResources(tabId, [resource.id], "local");
    expect(dispatched).toHaveLength(1);
    expect(dispatched[0]).toMatchObject({
      url: target, hlsHint: true, cookies: "session=final", headers: { Authorization: "Bearer final" },
    });
  });

  test("仅正文识别时重复下载与缓存淘汰后均保留过滤后的认证头", async () => {
    const { start, body, downloadCandidate, downloadResources } = await setup();
    const { buildTabView } = await import("./tab-view");
    const { allRows } = await import("./view-model");
    start("A")();
    expect(tabState.getResources(tabId)).toHaveLength(0);
    const resource = body();
    expect(resource.headers).toEqual({ "X-Playback": "A", Authorization: "Bearer A" });
    const [row] = allRows(await buildTabView(tabId, { withHandoff: false }));
    await downloadCandidate(tabId, row.candidate.id, undefined, "local");
    expect(sawNetworkRequest(target)).toBe(true);
    await downloadCandidate(tabId, row.candidate.id, undefined, "local");
    start("B")(); // 清单正文不变，页面钩子不会重复上报。
    requestHeaderCache.prune(Date.now() + 90_000);
    await downloadResources(tabId, [resource.id], "local");
    expect(dispatched.map((r) => r.headers?.["X-Playback"])).toEqual(["A", "A", "B"]);
    expect(dispatched.map((r) => r.cookies)).toEqual(["session=A", "session=A", "session=B"]);
    for (const r of dispatched) {
      expect(r).toMatchObject({ url: target, hlsHint: true });
      expect(r.headers?.Range).toBeUndefined();
      expect(r.headers?.Cookie).toBeUndefined();
    }
  });

  test("同 URL 交错请求按标签页和帧隔离，单条与批量共用同一策略", async () => {
    const { start, body, downloadResources } = await setup();
    const batch = spyOn(dispatch, "sendBatchDownloadRequest").mockResolvedValue({ success: true, channel: "local" });
    try {
      const own = start("A");
      start("other-frame", { ...frame, frameId: 8 })();
      start("other-tab", { ...frame, tabId: tabId + 1 }, target, "other-tab")();
      own();
      const resource = body(frame, "xhr");
      expect(resource.headers?.["X-Playback"]).toBe("A");
      await downloadResources(tabId, [resource.id], "local");
      expect(dispatched[0].headers?.["X-Playback"]).toBe("A");
      expect(extractAuthFromCache("other-tab", target).headers?.["X-Playback"]).toBe("other-tab");
      tabState.ingestResources(tabId, page, [{
        url: "https://cdn.example/file.mp4", type: "video", detectedBy: "webRequest", size: 1_000_000,
      }]);
      await downloadResources(tabId, tabState.getResources(tabId).map((r) => r.id), "local");
      const [items] = batch.mock.calls[0];
      expect(items.find((r) => r.url === target)).toMatchObject({
        cookies: "session=A", headers: { "X-Playback": "A" }, hlsHint: true,
      });
    } finally {
      batch.mockRestore();
    }
  });

  test("跨文档、不同签名、失败和无法区分的请求不补凭据，仍能下载公开清单", async () => {
    const { start, body, downloadResources } = await setup();
    start("previous", { ...frame, documentId: "previous" })();
    start("different", frame, target.replace("cb=1", "cb=2"))();
    expect(body().headers).toBeUndefined();
    start("failed")(403);
    expect(body().headers).toBeUndefined();
    const old = start("old");
    start("overlap")();
    old();
    const resource = body();
    expect(resource.headers).toBeUndefined();
    await downloadResources(tabId, [resource.id], "local");
    expect(dispatched[0]).toMatchObject({ url: target, hlsHint: true, cookies: "" });
    expect(dispatched[0].headers?.Authorization).toBeUndefined();
  });

  test("正文先到时补齐同帧请求，复用地址的新文档不能继承旧凭据", async () => {
    const { start, body, downloadResources } = await setup();
    const respond = start("A");
    const resource = body();
    expect(resource.headers).toBeUndefined();
    respond();
    expect(resource.headers?.Authorization).toBe("Bearer A");
    const version = tabState.getTabVersion(tabId);
    start("A")();
    expect(tabState.getTabVersion(tabId)).toBe(version);
    const current = body({ ...frame, documentId: "next" });
    await downloadResources(tabId, [current.id], "local");
    expect(dispatched[0].cookies).toBe("");
    expect(dispatched[0].headers?.Authorization).toBeUndefined();
  });

  test("同地址取消认证后不复用旧 Cookie 和签名，迟到的旧响应不能回滚", async () => {
    const { start, body } = await setup();
    start("A")();
    const resource = body();
    const late = start("B");
    start("overlap")();
    late();
    expect(resource.headers?.["X-Playback"]).toBe("A");
    start("")();
    expect(resource.headers).toBeUndefined();
    expect(resource.cookies).toBe("");
    expect(resource.contextUnknown).toBe(false);
  });
});

test("无后缀 HLS 的自动档、指定画质和资源行均保留签名、类型和本机目标", async () => {
  const { downloadCandidate, downloadResources } = await import("./downloads");
  const { buildTabView } = await import("./tab-view");
  const { allRows } = await import("./view-model");
  const tab = 18201;
  const page = "https://site.example/watch";
  const master = "https://cdn.example/encfile?sign=a%2Fb";
  const hd = "https://cdn.example/play?sign=hd";
  const sd = "https://cdn.example/play?sign=sd";
  const settings = await getCachedSettings();
  settings.enableFluxdownProtocol = true;
  const { browser } = await import("wxt/browser");
  const navigate = spyOn(browser.tabs, "create").mockResolvedValue({} as Browser.tabs.Tab);
  const cookies = spyOn(browser.cookies, "getAll").mockImplementation(async ({ url }) =>
    url === hd ? [{ name: "session", value: "hd-only" } as Browser.cookies.Cookie] : []);
  tabState.syncTabPageUrl(tab, page, "document");
  try {
    tabState.ingestResources(tab, page, [{
      url: master, type: "video", mimeType: "application/octet-stream", size: 20487, detectedBy: "webRequest",
    }], { auth: { cookies: "session=test" } });
    tabState.addHlsPlaylist(tab, master, {
      children: [hd, sd], segmentDirs: [],
      variants: [{ url: hd, height: 1080 }, { url: sd, height: 720 }],
    }, page);
    const [row] = allRows(await buildTabView(tab, { withHandoff: false }));
    const { id, variants } = row.candidate;
    await downloadCandidate(tab, id, variants[0].id, undefined);
    await downloadCandidate(tab, id, variants[1].id, undefined);
    await downloadResources(tab, [tabState.getResources(tab)[0].id], undefined);
    expect(navigate).not.toHaveBeenCalled();
    expect(dispatched.map((request) => request.url)).toEqual([master, hd, master]);
    for (const request of dispatched) {
      expect(request).toMatchObject({ hlsHint: true, fileSize: -1, mimeType: "application/vnd.apple.mpegurl" });
    }
    expect(dispatched.map((request) => request.cookies)).toEqual(["session=test", "session=hd-only", "session=test"]);
    expect(cookies).toHaveBeenCalledWith({ url: hd, storeId: "test-store" });
    expect(sendDownloadRequest.mock.calls.map(([, channel]) => channel)).toEqual(["local", "local", "local"]);
    await downloadCandidate(tab, id, variants[2].id, "remote");
    expect(sendDownloadRequest.mock.calls.at(-1)?.[1]).toBe("remote");
    expect(dispatched.at(-1)).toMatchObject({ url: sd, hlsHint: true, cookies: "" });
  } finally {
    cookies.mockRestore();
    navigate.mockRestore();
    tabState.removeTab(tab);
  }
});

test("Android 单条和批量交接只标记明确选择的 HLS 媒体", async () => {
  const { androidSendDownloadRequest, androidSendBatchDownloadRequest } = await import("./android-handoff");
  const { browser } = await import("wxt/browser");
  const navigate = spyOn(browser.scripting, "executeScript");
  const media = {
    url: "https://cdn.example/play?sign=a%2Fb", filename: "clip.mp4", hlsHint: true,
    saveDir: "/media/剧集", routingHints: { contextUnknown: true },
  };
  const file = { url: "https://cdn.example/export", filename: "stations.m3u", mimeType: "audio/x-mpegurl" };
  try {
    expect((await androidSendDownloadRequest(media)).success).toBe(true);
    expect((await androidSendBatchDownloadRequest([file, media])).success).toBe(true);
    const intents = navigate.mock.calls.map(([call]) => call.args?.[0] as string);
    expect(intents[0]).toContain("intent://cdn.example/play?sign=a%2Fb#Intent;");
    expect(intents[0]).toContain(";S.com.fluxdown.extra.HLS_HINT=1;");
    expect(intents[0]).toContain(`;S.com.fluxdown.extra.SAVE_DIR=${encodeURIComponent(media.saveDir)};`);
    expect(intents[0]).toContain(`;S.com.fluxdown.extra.CAPTURE_ROUTING_HINTS=${encodeURIComponent(JSON.stringify(media.routingHints))};`);
    expect(intents[1]).not.toContain("HLS_HINT");
    expect(intents[2]).toBe(intents[0]);
  } finally {
    navigate.mockRestore();
  }
});

test.each([false, true])("本机批量按条目保留 HLS 意图和来源（旧版回退=%s）", async (legacy) => {
  const mimeType = "audio/x-mpegurl";
  const browserSource = { pageUrl: "https://radio.example/list", firstUrl: "https://radio.example/file" };
  const items = [
    { url: "https://radio.example/export", mimeType, fileSize: 20487, browserSource, nameHints: { linkText: "Stations" } },
    { url: "https://radio.example/play", mimeType, fileSize: -1, hlsHint: true, routingHints: { contextUnknown: true } },
  ];
  nativeDownloadReply = { success: true };
  nativeBatchReply = legacy ? { success: false, message: "unknown action: batch_download" } : { success: true };
  try {
    expect(await nativeMessaging.nmhSendBatchDownloadRequest(items)).toMatchObject({ success: true, acceptedBatchItems: 2 });
    expect(nmhFrames[0]).toMatchObject({ action: "batch_download", items });
    const singles = nmhFrames.slice(1);
    if (legacy) {
      expect(singles).toEqual(items.map((item) => expect.objectContaining({ action: "download", ...item })));
      expect(singles[0].hlsHint).toBeUndefined();
      expect(singles[1].browserSource).toBeUndefined();
    } else {
      expect(singles).toHaveLength(0);
    }
  } finally {
    nativeDownloadReply = nativeBatchReply = undefined;
  }
});

test("嗅探面板单条和勾选下载保留 M3U 附件，只有确认的媒体按 HLS 发送", async () => {
  const { installSniff } = await import("./sniff");
  const { downloadCandidate, downloadResources, downloadSelection } = await import("./downloads");
  const { buildTabView } = await import("./tab-view");
  const { allRows } = await import("./view-model");
  const { parseHlsResponse, normalizeHlsPlaylist } = await import("@/utils/hls-playlist");
  const tab = 18203;
  const page = "https://radio.example/list";
  const url = "https://radio.example/export?id=456";
  const mimeType = "audio/mpegurl";
  const file = { url, filename: "stations.m3u", mimeType, fileSize: 4096 };
  const view = () => buildTabView(tab, { withHandoff: false });
  const observe = (text: string) => {
    const playlist = normalizeHlsPlaylist(parseHlsResponse(text, url, mimeType));
    if (!playlist) throw new Error("missing playlist");
    tabState.addHlsPlaylist(tab, url, playlist, page);
  };
  installSniff();
  const onMainFrame = addHeadersReceived.mock.calls.at(-2)![0];
  tabState.syncTabPageUrl(tab, page, "document");
  try {
    // 页面钩子先上报宽松解析出的关联信息，文件名和原始 MIME 随后由响应头补齐。
    observe("#EXTM3U\n#EXTINF:-1,Station\nhttps://radio.example/live\n");
    onMainFrame({
      tabId: tab, url, type: "main_frame", frameId: 0, statusCode: 200,
      responseHeaders: [
        { name: "Content-Type", value: mimeType },
        { name: "Content-Length", value: "4096" },
        { name: "Content-Disposition", value: 'attachment; filename="stations.m3u"' },
      ],
    } as Browser.webRequest.OnHeadersReceivedDetails);
    const panel = await view();
    expect(allRows(panel)).toHaveLength(0);
    expect(panel.files).toHaveLength(1);
    const { resource } = panel.files[0];
    expect(resource).toMatchObject({ url, filename: file.filename, size: file.fileSize, mimeType });
    await downloadResources(tab, [resource.id], undefined);
    expect(dispatched[0]).toMatchObject(file);
    expect(dispatched[0].hlsHint).toBeUndefined();

    // 勾选同 MIME 的真实媒体和歌单，按面板行分别投递。
    const media = "https://radio.example/play?sign=a%2Fb";
    tabState.ingestResources(tab, page, [{ url: media, type: "stream", mimeType, detectedBy: "webRequest" }]);
    const mixed = await view();
    const [{ candidate }] = allRows(mixed);
    await downloadSelection(tab, [{ candidateId: candidate.id, variantId: candidate.variants[0].id }], [mixed.files[0].resource.id]);
    expect(dispatched).toHaveLength(3);
    expect(dispatched[1]).toMatchObject({ url: media, fileSize: -1, hlsHint: true });
    expect(dispatched[2]).toMatchObject(file);
    expect(dispatched[2].hlsHint).toBeUndefined();

    // 同一请求后续获得明确的 HLS 结构，面板与资源投递一起升级。
    observe("#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\n1.ts\n#EXT-X-ENDLIST\n");
    const updated = await view();
    expect(updated.files).toHaveLength(0);
    const row = allRows(updated).find((r) => r.candidate.variants[0].videoUrl === url)!;
    expect(row.candidate.source).toBe("hls");
    await downloadCandidate(tab, row.candidate.id, row.candidate.variants[0].id, undefined);
    await downloadResources(tab, [resource.id], undefined);
    expect(dispatched).toHaveLength(5);
    for (const request of dispatched.slice(3)) {
      expect(request).toMatchObject({ url, fileSize: -1, hlsHint: true, mimeType: "application/vnd.apple.mpegurl" });
    }
  } finally {
    tabState.removeTab(tab);
  }
});

test("批量下载里只有 HLS 忽略清单大小，普通 MP4 仍带文件大小", async () => {
  const { downloadResources } = await import("./downloads");
  const tab = 18202;
  const page = "https://site.example/watch";
  const playlist = "https://cdn.example/encfile?sign=a%2Fb";
  const attachment = "https://radio.example/export?id=456";
  const video = "https://cdn.example/clip.mp4";
  const batch = spyOn(dispatch, "sendBatchDownloadRequest").mockResolvedValue({ success: true, channel: "local" });
  const settings = await getCachedSettings();
  settings.enableFluxdownProtocol = true;
  tabState.syncTabPageUrl(tab, page, "document");
  try {
    tabState.ingestResources(tab, page, [
      { url: playlist, type: "stream", mimeType: "audio/mpegurl", size: 20487, detectedBy: "webRequest" },
      { url: attachment, type: "stream", mimeType: "audio/mpegurl", size: 4096, detectedBy: "webRequest",
        filename: "stations.m3u", isAttachment: true },
      { url: video, type: "video", mimeType: "video/mp4", size: 9_000_000, detectedBy: "webRequest" },
    ]);
    await downloadResources(tab, tabState.getResources(tab).map((r) => r.id), undefined);
    expect(batch).toHaveBeenCalledTimes(1);
    const [items, target] = batch.mock.calls[0];
    expect(target).toBe("local");
    expect(items.find((item) => item.url === playlist)).toMatchObject({ hlsHint: true, mimeType: "application/vnd.apple.mpegurl", fileSize: -1 });
    const file = items.find((item) => item.url === attachment);
    expect(file).toMatchObject({ filename: "stations.m3u", fileSize: 4096 });
    expect(file?.hlsHint).toBeUndefined();
    expect(items.find((item) => item.url === video)).toMatchObject({ mimeType: "video/mp4", fileSize: 9_000_000 });
  } finally {
    batch.mockRestore();
    tabState.removeTab(tab);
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

test("only a manual send synthesizes a User-Agent; an observed one is preserved", async () => {
  await sendToFluxDown({ url });
  await sendToFluxDown({ url, origin: "intercept", capturedRequest: capturedGet("public") });
  await sendToFluxDown({
    url, origin: "intercept", capturedRequest: capturedGet("ua", { "uSeR-aGeNt": "Original UA" }),
  });
  expect(dispatched.map((request) => request.headers)).toEqual([
    { "User-Agent": navigator.userAgent }, undefined, { "uSeR-aGeNt": "Original UA" },
  ]);
});

test("a fresh manual URL never takes credentials from an unrelated transaction for the exact URL", async () => {
  const { onSendHeaders } = listenForRequests();
  onSendHeaders({ url, requestId: "unrelated", method: "GET", type: "media", tabId: 22,
    frameId: 0, parentFrameId: -1, timeStamp: 0,
    requestHeaders: [{ name: "Cookie", value: "session=private" }, { name: "Authorization", value: "Bearer private" }],
  });
  await sendToFluxDown({ url, tabId: 11 });
  expect(dispatched[0].cookies).toBe("");
  expect(dispatched[0].headers).toEqual({ "User-Agent": navigator.userAgent });
});

test("a manual batch ignores another tab's POST and keeps a timed-out cookie lookup local", async () => {
  // Both modules must load after the browser fixture is installed.
  const { browser } = await import("wxt/browser");
  const { downloadManualUrls } = await import("./downloads");
  const { onBeforeRequest, onSendHeaders } = listenForRequests();
  const post = { url, requestId: "another-tab", method: "POST", type: "main_frame", tabId: 22,
    frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  onBeforeRequest({ ...post, requestBody: { formData: { private: ["other-tab"] } } });
  onSendHeaders({ ...post, requestHeaders: [{ name: "Authorization", value: "Bearer private" }] });
  const late = Promise.withResolvers<Browser.cookies.Cookie[]>();
  const cookies = spyOn(browser.cookies, "getAll").mockReturnValueOnce(late.promise).mockResolvedValueOnce([]);
  const batch = spyOn(dispatch, "sendBatchDownloadRequest").mockResolvedValue({ success: true, channel: "local" });
  vi.useFakeTimers();
  try {
    const result = downloadManualUrls([url, `${url}&public`], "https://oa.example.com/page", 11);
    await flushBrowserEvents();
    expect(cookies).toHaveBeenCalledWith({ url, storeId: "test-store" });
    vi.advanceTimersByTime(501);
    expect(await result).toMatchObject({ success: true });
    const [first, second] = batch.mock.calls[0][0];
    expect(first).toMatchObject({ url, cookies: "", routingHints: { contextUnknown: true } });
    expect(first.headers).toEqual({ "User-Agent": navigator.userAgent });
    expect(first.method).toBeUndefined();
    expect(first.body).toBeUndefined();
    expect(second.routingHints?.contextUnknown).toBeUndefined();
    expect(requestRecordCache.getForRequest(url, post.requestId)).toMatchObject({ method: "POST", hasBody: true });
  } finally {
    late.resolve([]);
    batch.mockRestore();
    cookies.mockRestore();
  }
});

test("a manual multi-chunk selection reports all outcomes for 1002 links", async () => {
  // Load both modules after installing the browser fixture.
  const { downloadManualUrls } = await import("./downloads");
  const { t } = await import("@/utils/i18n");
  const links = Array.from({ length: 1002 }, (_, i) => `${url}&manual=${i}`);
  const batch = spyOn(dispatch, "sendBatchDownloadRequest")
    .mockResolvedValueOnce({
      success: true, channel: "local",
      data: { failedCount: 1, uncertainCount: 1, pendingCount: 998 },
    })
    .mockResolvedValueOnce({ success: false, channel: "local", message: "queue_full" });
  try {
    expect(await downloadManualUrls(links, undefined, 11, "local")).toMatchObject({
      success: false, message: expect.stringContaining("queue_full"), deliveryUncertain: true,
      failedCount: 3, uncertainCount: 1, pendingCount: 998,
      warning: `${t("notify.deliveryReport", { failed: "3", uncertain: "1" })} ${t("notify.deliveryPending", { count: "998" })}`,
    });
    expect(batch.mock.calls.map(([items, target]) => [items.map(({ url }) => url), target])).toEqual([
      [links.slice(0, 1000), "local"],
      [links.slice(1000), "local"],
    ]);
  } finally {
    batch.mockRestore();
  }
});

test("a POST-to-GET redirect can be taken over using only the final request's own headers", async () => {
  const onFilename = await listenForFilenames();
  const { onBeforeRequest, onBeforeRedirect, onSendHeaders, respond } = listenForRequests();
  const source = "https://source.example/start";
  const nav = { requestId: "redirected", type: "main_frame", tabId: 1, frameId: 0,
    parentFrameId: -1, timeStamp: 0 } as const;
  onBeforeRequest({ ...nav, url: source, method: "POST", requestBody: { formData: { id: ["42"] } } });
  onSendHeaders({ ...nav, url: source, method: "POST", requestHeaders: [{ name: "Cookie", value: "session=source" }] });
  onBeforeRedirect({ ...nav, url: source, redirectUrl: url, method: "POST",
    statusCode: 303, statusLine: "HTTP/1.1 303 See Other", fromCache: false });
  onBeforeRequest({ ...nav, url, method: "GET" });
  onSendHeaders({ ...nav, url, method: "GET", requestHeaders: [{ name: "Authorization", value: "Bearer final" }] });
  respond({ ...nav, url, method: "GET" });
  const item = downloadItem(129800 + seq, source, url);
  onFilename(item, () => {});
  await Bun.sleep(0);

  expect(cancel.mock.calls).toEqual([[item.id]]);
  expect(dispatched).toHaveLength(1);
  expect(dispatched[0]).toMatchObject({ url, cookies: "", headers: {
    Authorization: "Bearer final",
  } });
  expect(dispatched[0].method).toBeUndefined();
  expect(dispatched[0].body).toBeUndefined();
});

test("request header cache prefers the exact URL and restricts cross-origin fallback", () => {
  const { onSendHeaders } = listenForRequests();
  const sameOrigin = "https://oa.example.com/start";
  const otherOrigin = "https://oa.example.com:8443/start";
  const event = { method: "GET", type: "xmlhttprequest", tabId: 11,
    frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  for (const [requestId, location, token] of [
    ["same", sameOrigin, "same"],
    ["other", otherOrigin, "other"],
    ["other", url, "final"],
  ] as const) {
    onSendHeaders({ ...event, url: location, requestId, requestHeaders: [
      { name: "Cookie", value: `session=${token}` }, { name: "Authorization", value: `Bearer ${token}` },
    ] });
  }
  expect(extractAuthFromCache("same", url)).toMatchObject({ contextUnknown: true, cookies: undefined });
  expect(extractAuthFromCache("other", otherOrigin)).toMatchObject({ contextUnknown: true, headers: undefined });
  expect(extractAuthFromCache("other", url)).toMatchObject({
    contextUnknown: false, cookies: "session=final", headers: { Authorization: "Bearer final" },
  });
});

test("an empty exact cache record still wins, and an invalid or non-HTTP(S) hop cannot supply fallback", () => {
  const { onSendHeaders } = listenForRequests();
  const event = { method: "GET", type: "xmlhttprequest", tabId: 11,
    frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  for (const source of [`blob:${url}`, "not-a-url"]) {
    onSendHeaders({ ...event, url: source, requestId: "redirect", requestHeaders: [{ name: "Authorization", value: "Bearer old" }] });
    onSendHeaders({ ...event, url, requestId: "redirect", requestHeaders: [] });
    expect(extractAuthFromCache("redirect", url)).toEqual({ cookies: "", headers: undefined, contextUnknown: false });
    expect(extractAuthFromCache("redirect", source)).toMatchObject({ contextUnknown: true, headers: undefined });
  }
});

test("sniffing reads only the headers for the exact request and URL", () => {
  const { onSendHeaders } = listenForRequests();
  const event = { url, method: "GET", type: "media", tabId: 11,
    frameId: 0, parentFrameId: -1, timeStamp: 0 } as const;
  onSendHeaders({ ...event, requestId: "empty", requestHeaders: [] });
  onSendHeaders({ ...event, requestId: "other", requestHeaders: [{ name: "Cookie", value: "session=other" }] });
  expect(extractAuthFromCache("empty", url)).toEqual({ cookies: "", headers: undefined, contextUnknown: false });
  expect(extractAuthFromCache("other", `https://other.example/${url}`)).toMatchObject({
    cookies: undefined, headers: undefined, contextUnknown: true,
  });
  expect(extractAuthFromCache("other", url).cookies).toBe("session=other");
});

test("URL-only protocol drops only the page referrer and UA that were synthesized", () => {
  const referrer = "https://oa.example.com/page";
  const request = { url, ...manualReplayContext(url, referrer, {}, true) };
  expect(canUseLegacyProtocol(request)).toBe(true);
  expect(canUseLegacyProtocol({ ...request, ...manualReplayContext(url, referrer, {}, false) })).toBe(false);
  expect(canUseLegacyProtocol({ ...request, ...manualReplayContext(url, referrer, { "user-agent": navigator.userAgent }, true) })).toBe(false);
  expect(canUseLegacyProtocol({ ...request, saveDir: "/explicit" })).toBe(false);
  expect(canUseLegacyProtocol({ ...request, fileSize: -1 })).toBe(false);
  expect(canUseLegacyProtocol({ ...request, method: "POST" })).toBe(false);
});

test("an unverified context is delivered locally by default without discarding available metadata", async () => {
  const settings = await getCachedSettings();
  settings.remoteMode = "always";
  const remote = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json({ success: true }));
  const { browser } = await import("wxt/browser");
  const cookies = spyOn(browser.cookies, "getAll").mockRejectedValueOnce(new Error("withheld"));
  const referrer = "https://oa.example.com/page";
  try {
    const input = { url, referrer, pageReferrer: true, tabId: 11, storedHeaders: { "user-agent": "site UA" } };
    await sendToFluxDown(input);
    expect(cookies).toHaveBeenCalledWith({ url, storeId: "test-store" });
    expect(dispatched[0]).toMatchObject({
      referrer, headers: { "user-agent": "site UA" },
      routingHints: { pageReferrer: true, contextUnknown: true },
    });
    nativeDownloadReply = { message: "app_not_reached" };
    expect(await sendViaLiveRoutes(dispatched[0])).toMatchObject({ success: false, channel: "local" });
    expect(remote).not.toHaveBeenCalled();
    expect(await sendViaLiveRoutes(dispatched[0], "remote")).toMatchObject({ success: true, channel: "remote" });
    expect(JSON.parse(String(remote.mock.calls[0]?.[1]?.body))).toMatchObject({
      referrer, headers: { "user-agent": "site UA" }, routingHints: { contextUnknown: true },
    });
  } finally {
    nativeDownloadReply = undefined;
    cookies.mockRestore();
    remote.mockRestore();
  }
});

test("restored observed resources keep cookie provenance in single and batch remote sends", async () => {
  const { browser } = await import("wxt/browser");
  const { downloadResources } = await import("./downloads");
  const pageUrl = "https://files.example.com/gallery";
  const bareUrl = `${pageUrl}/public.zip`;
  const privateUrl = `${pageUrl}/private.zip`;
  const tabId = 21855;
  const session = storage.session = createStorageArea();
  const key = `fluxdown_tab_${tabId}`;
  const query = spyOn(browser.tabs, "query").mockResolvedValueOnce([{ id: tabId, url: pageUrl } as Browser.tabs.Tab]);
  const cookieStores = spyOn(browser.cookies, "getAllCookieStores")
    .mockResolvedValue([{ id: "live-store", tabIds: [tabId] }]);
  const cookies = spyOn(browser.cookies, "getAll")
    .mockResolvedValue([{ name: "session", value: "replacement" } as Browser.cookies.Cookie]);
  const batch = spyOn(dispatch, "sendBatchDownloadRequest").mockResolvedValue({ success: true, channel: "remote" });
  vi.useFakeTimers();
  try {
    tabState.syncTabPageUrl(tabId, pageUrl, "tab");
    for (const [target, captured] of [[bareUrl, ""], [privateUrl, "session=do-not-persist"]]) {
      tabState.ingestResources(tabId, pageUrl, [{
        url: target, type: "archive", detectedBy: "webRequest", isAttachment: true,
      }], { auth: { cookies: captured, contextUnknown: false } });
    }
    vi.advanceTimersByTime(1_000);
    await flushBrowserEvents();

    const saved = session.data[key] as PersistedTab;
    expect(saved.resources.find((item) => item.url === bareUrl)?.cookies).toBe("");
    expect(saved.resources.find((item) => item.url === privateUrl)).toMatchObject({ contextUnknown: true });
    expect(JSON.stringify(saved)).not.toContain("do-not-persist");
    tabState.removeTab(tabId);
    await session.set({ [key]: saved });
    await tabState.restoreTabState();

    const resources = tabState.getResources(tabId);
    for (const item of resources) await downloadResources(tabId, [item.id], "remote");
    await downloadResources(tabId, resources.map((item) => item.id), "remote");
    expect(cookieStores).not.toHaveBeenCalled();
    expect(cookies).not.toHaveBeenCalled();
    for (const requests of [dispatched, batch.mock.calls[0]![0]]) {
      expect(requests.find((request) => request.url === bareUrl)?.cookies).toBe("");
      expect(requests.find((request) => request.url === bareUrl)?.routingHints?.contextUnknown).toBeUndefined();
      expect(requests.find((request) => request.url === privateUrl)).toMatchObject({
        cookies: "", routingHints: { contextUnknown: true },
      });
    }
  } finally {
    tabState.removeTab(tabId);
    storage.session = undefined;
    batch.mockRestore();
    cookies.mockRestore();
    cookieStores.mockRestore();
    query.mockRestore();
  }
});

test("a settled capture receipt stays pollable without telling the user to wait", async () => {
  const data = { transactionIds: ["settled-confirmation"], dispatchedCount: 1, pendingCount: 0 };
  response = { success: true, channel: "remote", data };
  const result = await sendToFluxDown({ url, capturedRequest: capturedGet("settled") });
  expect(result.data).toEqual(data);
  expect(result.warning).toBeUndefined();
});

test("acknowledged dispatch issues and deferred confirmations remain handled", async () => {
  for (const [data, uncertain] of [
    [{ dispatchedCount: 0, uncertainCount: 1 }, true],
    [{ transactionIds: ["pending-confirmation"], pendingCount: 1 }, undefined],
    [{ transactionIds: ["legacy-pending-confirmation"] }, undefined],
  ] as const) {
    response = { success: true, channel: "local", data };
    const result = await sendToFluxDown({ url, capturedRequest: capturedGet("public") });
    expect(result).toMatchObject({ success: true, data, warning: expect.any(String) });
    expect(result.deliveryUncertain).toBe(uncertain);
    await fallbackAfterSendFailure(result);
  }
  expect(browserDownload).not.toHaveBeenCalled();
});

for (const [action, send] of [
  ["task_op", (taskId: string) => nativeMessaging.nmhTaskOp("remove", taskId)],
  ["open_file", nativeMessaging.nmhOpenFile],
  ["reveal_file", nativeMessaging.nmhRevealFile],
] as const) {
  test(`${action} reconnects once after explicit non-delivery`, async () => {
    const notSent = { success: false, message: "native_request_not_delivered" };
    nativeTaskReplies.push(notSent, { success: true });
    expect((await send("task-1")).success).toBe(true);
    expect(nativeTaskPosts.map(({ action, taskId, op }) => ({ action, taskId, op }))).toEqual([
      { action, taskId: "task-1", op: action === "task_op" ? "remove" : undefined },
      { action, taskId: "task-1", op: action === "task_op" ? "remove" : undefined },
    ]);
    expect(nativeTaskPosts[0].connection).not.toBe(nativeTaskPosts[1].connection);

    nativeTaskPosts.length = 0;
    nativeTaskReplies.push(notSent, notSent);
    expect(await send("task-2")).toMatchObject({ ...notSent, deliveryNotSent: true });
    expect(nativeTaskPosts.map(({ taskId }) => taskId)).toEqual(["task-2", "task-2"]);
  });

  test(`${action} is not replayed after an uncertain or ambiguous failure`, async () => {
    for (const message of ["native_delivery_uncertain", "app_not_running", "timeout"]) {
      nativeTaskPosts.length = 0;
      nativeTaskReplies.push({ success: false, message });
      const result = await send("task-1");
      expect(result).toMatchObject({ success: false, message });
      if (message === "native_delivery_uncertain") expect(result.deliveryUncertain).toBe(true);
      expect(nativeTaskPosts.map(({ taskId }) => taskId)).toEqual(["task-1"]);
    }
  });
}

test("remote fan-out preserves save directories and original receipt positions on an ambiguous partial batch", async () => {
  const items = [
    { url: `${url}&first`, saveDir: "/target/first" },
    { url: `${url}&second`, routingHints: { contextUnknown: true } },
    { url: `${url}&third`, saveDir: "/target/third" },
  ];
  const bodies: unknown[] = [];
  const remote = spyOn(globalThis, "fetch").mockImplementation(async (target, init) => {
    expect(target).toBe(`${remoteUrl}/download`);
    const body = JSON.parse(String(init?.body));
    bodies.push(body);
    if (body.url === items[0].url) return Response.json({ success: true, data: { dispatchedCount: 1 } });
    if (body.url === items[1].url) {
      return Response.json({ success: true, data: { transactionIds: ["pending"], pendingCount: 1 } });
    }
    throw new Error("receipt lost");
  });
  try {
    expect(await dispatch.sendBatchDownloadRequest(items, { remoteUrl, remoteToken })).toMatchObject({
      success: true, deliveryUncertain: true,
      data: { transactionIds: [null, "pending", null], dispatchedCount: 1, pendingCount: 1, uncertainCount: 1 },
    });
    expect(bodies).toEqual(items);
  } finally {
    remote.mockRestore();
  }
});

describe("sendToFluxDown optional browser naming hints", () => {
  test("offers the captured names separately from the server filename", async () => {
    const filename = "official-2026-12.pdf";
    const nameHints = { linkText: "December Notice", pageTitle: "Announcements" };
    await sendToFluxDown({ url, filename, nameHints, origin: "intercept" });
    expect(dispatched[0]).toMatchObject({ filename, nameHints });
  });

  test("omits naming hints when there is no verified browser click", async () => {
    await sendToFluxDown({ url, filename: "official.pdf", origin: "intercept" });
    expect(dispatched[0]).not.toHaveProperty("nameHints");
  });

  test("does not add naming hints to manual and plugin deliveries", async () => {
    await sendToFluxDown({ url, nameHints: { linkText: "December Notice" } });
    expect(dispatched[0]).not.toHaveProperty("nameHints");
  });
});

describe("browser download provenance transport", () => {
  test("sends the same browser evidence to local NMH and remote HTTP without replaying first-hop credentials", async () => {
    const at = Date.now();
    const capture = new BrowserDownloadSourceCapture(() => at);
    const firstUrl = "https://origin.example.test/export";
    const pageUrl = "https://origin.example.test/reports/2026";
    const referrer = "https://origin.example.test/";
    const first = { requestId: "export", tabId: 1, url: firstUrl };
    const final = { ...first, url };
    capture.beginRequest({ ...first, type: "main_frame", frameId: 0, originUrl: pageUrl });
    capture.observeRedirect(first, url);
    capture.observeResponse(final);
    const source = capture.takeDownload(firstUrl, url, referrer, new Date(at).toISOString());

    requestRecordCache.record("first-hop", firstUrl, "POST", true, at);
    const capturedRequest = capturedGet("final-hop", { Referer: referrer });
    requestHeaderCache.set(firstUrl, {
      cookies: "token=first-hop",
      headers: { Authorization: "Bearer first-hop" },
      ts: at,
      navigationPreload: false,
    });

    const browserSource = { pageUrl, firstUrl };
    const nameHints = { linkText: "Reports" };
    const expected = { url, referrer, browserSource, nameHints, cookies: "" };
    const cfg = { remoteUrl: "https://fluxdown.example.test", remoteToken: "test-token" };
    const fetchCall = spyOn(globalThis, "fetch").mockImplementation(async () => Response.json({ success: true }));
    try {
      await sendToFluxDown({ url, referrer, browserSource: source, nameHints, capturedRequest, origin: "intercept" });
      const request = dispatched[0];

      nativeDownloadReply = { success: true };
      nativeBatchReply = { success: true };
      expect(await nativeMessaging.nmhSendDownloadRequest(request)).toMatchObject({ success: true });
      expect(nmhFrames[0]).toMatchObject({ action: "download", ...expected });
      expect(nmhFrames[0]).not.toHaveProperty("headers.Authorization");
      expect(nmhFrames[0]).not.toHaveProperty("method");
      expect(nmhFrames[0]).not.toHaveProperty("body");

      expect(await remoteSendDownloadRequest(request, cfg)).toMatchObject({ success: true });
      const [address, init] = fetchCall.mock.calls[0];
      expect(address).toBe(`${cfg.remoteUrl}/download`);
      const payload = JSON.parse(String(init?.body));
      expect(payload).toMatchObject(expected);
      expect(payload).not.toHaveProperty("method");
      expect(payload).not.toHaveProperty("body");
      expect(payload).not.toHaveProperty("headers.Authorization");

      expect(await nativeMessaging.nmhSendBatchDownloadRequest([request, { url: firstUrl }])).toMatchObject({ success: true });
      expect(nmhFrames[1]).toMatchObject({ action: "batch_download", items: [{ url, browserSource, nameHints }, { url: firstUrl }] });
      expect((nmhFrames[1].items as object[])[1]).not.toHaveProperty("browserSource");
    } finally {
      fetchCall.mockRestore();
      nativeDownloadReply = nativeBatchReply = undefined;
      requestHeaderCache.delete(firstUrl);
    }
  });

  test("omits provenance when capture did not verify a source and for non-capture sends", async () => {
    await sendToFluxDown({ url, referrer: "https://another.test/", origin: "intercept" });
    await sendToFluxDown({ url, browserSource: { pageUrl: "https://another.test/" } });
    expect(dispatched[0]).not.toHaveProperty("browserSource");
    expect(dispatched[1]).not.toHaveProperty("browserSource");
  });
});
