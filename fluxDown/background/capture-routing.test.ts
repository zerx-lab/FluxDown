import { beforeEach, expect, mock, spyOn, test } from "bun:test";
import type { Browser } from "wxt/browser";
import { createStorageArea } from "@/utils/storage-mock.test-util";
import type { ApiResponse } from "@/utils/native-messaging";
import type { SendInput } from "./sender";
import { REMOTE_SETTINGS_KEY } from "@/utils/remote-settings";

// Bun's module mocks are process-wide. Exercise the real listeners without replacing
// the browser used by other test files (or depending on which file runs first).
const isolated = "FLUXDOWN_CAPTURE_ROUTING_TEST";
if (process.env[isolated] !== "1") {
  test.each(["Chromium", "Firefox"])("browser capture routing and policy (%s)", async (engine) => {
    const firefox = engine === "Firefox";
    const filter = firefox ? ["-t", "^Firefox"] : [];
    const child = Bun.spawn([process.execPath, "test", ...filter, import.meta.path], {
      env: { ...process.env, FIREFOX: firefox ? "1" : "", [isolated]: "1" },
      stdout: "ignore",
      stderr: "pipe",
    });
    const output = await new Response(child.stderr).text();
    if (await child.exited) throw new Error(output);
  });
} else {
  type Request = Browser.webRequest.OnBeforeRequestDetails;
  type Redirect = Browser.webRequest.OnBeforeRedirectDetails;
  type Response = Browser.webRequest.OnHeadersReceivedDetails;
  type Item = Browser.downloads.DownloadItem & { finalUrl?: string };
  type Sender = Browser.runtime.MessageSender;

  function event<Args extends unknown[]>(typeOf?: (first: Args[0]) => string) {
    const listeners = new Map<(...args: Args) => unknown, string[] | undefined>();
    return {
      addListener: (listener: (...args: Args) => unknown, filter?: { types?: string[] }) => {
        listeners.set(listener, filter?.types);
      },
      removeListener: (listener: (...args: Args) => unknown) => listeners.delete(listener),
      emit(...args: Args) {
        let result: unknown;
        for (const [listener, types] of listeners) {
          if (!types || types.includes(typeOf!(args[0]))) {
            const value = listener(...args);
            if (value !== undefined) result = value;
          }
        }
        return result;
      },
    };
  }

  const onMessage = event<[unknown, Sender, (reply: unknown) => void]>();
  const onBeforeRequest = event<[Request]>((details) => details.type);
  const onBeforeRedirect = event<[Redirect]>((details) => details.type);
  const onHeadersReceived = event<[Response]>((details) => details.type);
  const onSendHeaders = event<[Browser.webRequest.OnSendHeadersDetails]>((details) => details.type);
  const onCompleted = event<[Request]>((details) => details.type);
  const onErrorOccurred = event<[Request]>((details) => details.type);
  const onCreated = event<[Item]>();
  const onDeterminingFilename = event<[Item, () => void]>();
  const onChanged = event<[Record<string, unknown>, string]>();
  const local = createStorageArea();
  const sync = createStorageArea();
  const syncGet = sync.get;
  const localGet = local.get;
  const profilesKey = "fluxdown_site_profiles";
  let settingsReady: Promise<void> | undefined;
  let profilesReady: Promise<void> | undefined;
  let coldTabPage: Promise<string> | undefined;
  sync.get = async (key) => {
    await settingsReady;
    return syncGet(key);
  };
  local.get = async (key) => {
    if (key === profilesKey) await profilesReady;
    return localGet(key);
  };

  const sent: SendInput[] = [];
  const nativeFrames: Array<Record<string, unknown>> = [];
  const cancelled: number[] = [];
  const retried: Browser.downloads.DownloadOptions[] = [];
  const notices: { title: string; message: string }[] = [];
  const rejection = { success: false, message: "queue_full" } satisfies ApiResponse;
  const lostReply = { success: false, message: "app_not_running", data: { outcomeUnknown: true } };
  let useWireDelivery: boolean;
  let nativeBatchReplies: ApiResponse[];
  let nativeDownloadReply: ApiResponse;
  let searched: Item | undefined;
  mock.module("wxt/browser", () => ({
    browser: {
      runtime: {
        onMessage,
        getPlatformInfo: async () => ({ os: "linux" }),
        connectNative() {
          const replies = event<[unknown]>();
          return {
            onMessage: replies,
            onDisconnect: event(),
            disconnect() {},
            postMessage(frame: Record<string, unknown>) {
              nativeFrames.push(frame);
              const { action, msg_id } = frame;
              const reply = action === "download" ? nativeDownloadReply
                : action === "batch_download" ? nativeBatchReplies.shift()
                : { success: true };
              queueMicrotask(() => replies.emit({ ...reply, msg_id }));
            },
          };
        },
      },
      storage: { sync, local, onChanged },
      webRequest: { onBeforeRequest, onBeforeRedirect, onHeadersReceived, onCompleted, onErrorOccurred, onSendHeaders },
      tabs: { get: async () => ({ url: await coldTabPage }) },
      cookies: { getAll: async () => [] },
      notifications: {
        create: (opts: { title: string; message: string }) => { notices.push(opts); },
      },
      downloads: {
        onCreated, onDeterminingFilename: process.env.FIREFOX ? undefined : onDeterminingFilename,
        onChanged: event(),
        cancel: async (id: number) => {
          cancelled.push(id);
          if (searched?.id === id) searched = { ...searched, state: "interrupted" };
        },
        download: async (opts: Browser.downloads.DownloadOptions) => { retried.push(opts); return 1; },
        erase: async ({ id }: { id: number }) => {
          if (searched?.id === id) searched = undefined;
          return [];
        },
        search: async ({ id }: { id: number }) => searched?.id === id ? [searched] : [],
      },
    },
  }));
  const notify = await import("./notify");
  spyOn(notify, "sleep").mockImplementation(async () => {});

  const { browserDownloadSource } = await import("./browser-download-source");
  const { downloadNameHints } = await import("./download-name-hints");
  const { markAppUp } = await import("./breaker");
  const { installIntercept, isInterceptActive, setInterceptListenersActive } = await import("./intercept");
  const { installMessages } = await import("./messages");
  const { installRequestCache, requestRecordCache } = await import("./request-cache");
  const { getCachedProfiles, getCachedSettings, installSettingsCacheListener } = await import("./settings-cache");
  const { installSniff } = await import("./sniff");
  const { loadServiceWorkerScopes } = await import("./sw-scopes");
  const { syncTabPageUrl } = await import("./tab-state");
  const sender = await import("./sender");
  const { sendToFluxDown, fallbackAfterSendFailure } = sender;
  const { downloadManualUrls } = await import("./downloads");
  const { effectiveRemoteMode, sendBatchDownloadRequest } = await import("@/utils/download-dispatch");
  const { t } = await import("@/utils/i18n");
  spyOn(sender, "sendToFluxDown").mockImplementation(async (input) => {
    sent.push(input);
    if (useWireDelivery) return sendToFluxDown(input);
    return { success: true };
  });
  installSettingsCacheListener();
  installRequestCache(isInterceptActive);
  installSniff();
  installMessages();
  installIntercept();

  const PAGE = "https://press.test/announcements?year=2026";
  let seq = 0;
  let href = "";
  let file = "";
  beforeEach(() => {
    seq++;
    href = `https://press.test/get?id=${seq}`;
    file = `https://cdn.test/notice-${seq}.txt`;
    settingsReady = profilesReady = undefined;
    coldTabPage = undefined;
    sync.data = { settings: { enabled: true, resourceSniffing: false, interceptMode: "all" } };
    local.data[profilesKey] = {};
    delete local.data[REMOTE_SETTINGS_KEY];
    delete local.data.stats;
    onChanged.emit({ settings: {} }, "sync");
    onChanged.emit({ [profilesKey]: {} }, "local");
    sent.length = cancelled.length = 0;
    retried.length = notices.length = 0;
    nativeFrames.length = 0;
    nativeBatchReplies = [];
    useWireDelivery = false;
    nativeDownloadReply = { ...rejection, data: { quiet: true } };
    searched = undefined;
    requestRecordCache.clear();
    markAppUp();
    setInterceptListenersActive(false);
    setInterceptListenersActive(true);
  });

  const clickId = (frameId: number) => `click-${seq}-${frameId}`;
  const clickSender = (frameId: number) => ({ url: PAGE, frameId, tab: { id: seq, url: PAGE } } as Sender);

  function finishClick(canceled: boolean, frameId = 0): void {
    onMessage.emit({ action: "downloadLinkClickFinished", clickId: clickId(frameId), canceled }, clickSender(frameId), () => {});
  }

  function click(url = href, frameId = 0, confirm = true): Promise<unknown> {
    return new Promise((resolve, reject) => {
      const reply = onMessage.emit({
        action: "downloadLinkClick", clickId: clickId(frameId), href: url, linkText: "December notice", pageTitle: "Announcements",
        pageUrl: "https://not-the-sender.test/",
      }, clickSender(frameId), resolve);
      if (confirm) finishClick(false, frameId);
      if (process.env.FIREFOX) Promise.resolve(reply).then(resolve, reject);
    });
  }

  function request(type: Request["type"], url: string, requestId = `request-${seq}`): Request {
    return {
      type, requestId, url, tabId: seq, frameId: 0, method: "GET", timeStamp: Date.now(), initiator: "https://press.test",
    } as Request;
  }

  function headers(details: Request, responseHeaders: Browser.webRequest.HttpHeader[] = []) {
    const timeStamp = Date.now();
    onSendHeaders.emit({ ...details, timeStamp, requestHeaders: [] } as Browser.webRequest.OnSendHeadersDetails);
    return onHeadersReceived.emit({ ...details, timeStamp, statusCode: 200, responseHeaders } as Response);
  }

  function download(url: string, finalUrl = url, referrer?: string): Item {
    return {
      id: seq, url, finalUrl, referrer, startTime: new Date().toISOString(), state: "in_progress",
      fileSize: 128, mime: "", filename: "notice.txt",
    } as Item;
  }

  function holdPolicies() {
    const settings = Promise.withResolvers<void>();
    const profiles = Promise.withResolvers<void>();
    settingsReady = settings.promise;
    profilesReady = profiles.promise;
    return () => { settings.resolve(); profiles.resolve(); };
  }

  const drain = () => new Promise<void>((resolve) => setImmediate(resolve));
  const currentPolicy = () => Promise.all([getCachedSettings(), getCachedProfiles()]);

  const paths = ["onCreated", "warm filename", "cold filename"] as const;
  type InterceptPath = (typeof paths)[number];
  const attachment = [{ name: "Content-Type", value: "application/octet-stream" }];

  async function decideDownload(item: Item, path: InterceptPath): Promise<void> {
    searched = item;
    if (path === "onCreated") {
      onCreated.emit(item);
      await drain();
      return;
    }

    const suggest = mock(() => {});
    if (path === "cold filename") {
      const releasePolicy = holdPolicies();
      onChanged.emit({ [profilesKey]: {} }, "local");
      onDeterminingFilename.emit(item, suggest);
      releasePolicy();
      expect(suggest).not.toHaveBeenCalled();
    } else {
      onDeterminingFilename.emit(item, suggest);
    }
    await drain();
    expect(suggest).toHaveBeenCalledTimes(cancelled.includes(item.id) ? 0 : 1);
  }

  test.each([
    { fallbackOnReject: true, channel: undefined },
    { fallbackOnReject: false, channel: undefined },
    { fallbackOnReject: true, channel: "local" as const },
  ])("a quiet confirmed desktop rejection overrides the legacy uncertainty marker: %o", async ({ fallbackOnReject, channel }) => {
    sync.data.settings = { ...sync.data.settings as object, fallbackOnReject, notifyLocalTask: true };
    nativeDownloadReply = {
      success: false,
      message: "daemon capture create failed: download rejected",
      data: {
        quiet: true, deliveryStatus: "uncertain",
        taskIds: [], accepted: 0, createdCount: 0, creationUnknown: 0,
        rejected: 1, unknown: 0, unattempted: 0,
      },
    };

    const details = request("main_frame", href);
    onBeforeRequest.emit(details);
    headers(details);
    const capturedRequest = requestRecordCache.getForRequest(href, details.requestId);
    const outcome = await sendToFluxDown({ url: href, filename: "report.pdf", origin: "intercept", channel, capturedRequest });
    expect(outcome).toMatchObject({ success: false, message: nativeDownloadReply.message });
    expect(outcome.deliveryUncertain).toBeUndefined();
    await fallbackAfterSendFailure(outcome);

    expect(notices).toEqual([]);
    expect(retried).toEqual(fallbackOnReject && !channel ? [{
      url: href,
      filename: "report.pdf",
    }] : []);
  });

  test("an unowned desktop rejection is reported when browser fallback is disabled", async () => {
    sync.data.settings = { ...sync.data.settings as object, fallbackOnReject: false, notifyLocalTask: false };
    nativeDownloadReply = rejection;

    const outcome = await sendToFluxDown({ url: href, origin: "intercept" });
    expect(outcome).toMatchObject(rejection);
    await fallbackAfterSendFailure(outcome);

    expect(notices).toEqual([expect.objectContaining({ message: expect.stringContaining("queue_full") })]);
    expect(retried).toEqual([]);
  });

  test("a lost capture reply keeps the held browser download without retry or a success claim", async () => {
    useWireDelivery = true;
    nativeDownloadReply = {
      success: false, message: "download outcome not confirmed", data: { deliveryStatus: "uncertain" },
    };
    sync.data.settings = { ...sync.data.settings as object, fallbackOnReject: true, notifyLocalTask: false };
    const remoteUrl = "https://remote.test";
    const remoteToken = "test-token";
    local.data[REMOTE_SETTINGS_KEY] = {
      remoteUrl, remoteToken, remoteMode: "fallback",
      remoteVerified: new Bun.CryptoHasher("sha256")
        .update(JSON.stringify([remoteUrl, remoteToken])).digest("hex"),
    };
    const remoteFetch = spyOn(globalThis, "fetch").mockImplementation(async () => Response.json({ success: true }));
    const item = download(href, href, PAGE);
    try {
      expect(await effectiveRemoteMode()).toBe("fallback");
      const details = request("main_frame", href);
      onBeforeRequest.emit(details);
      headers(details, attachment);
      const suggest = mock(() => {});
      for (const id of [item.id, item.id + 1000]) {
        searched = { ...item, id, startTime: new Date().toISOString() };
        onDeterminingFilename.emit(searched, suggest);
        await drain();
      }
      // The second item is a copy of the response the first one still holds.
      expect(cancelled).toEqual([item.id + 1000]);
      expect(suggest).toHaveBeenCalledTimes(1);
      expect(nativeFrames.filter((frame) => frame.action === "download")).toEqual([
        expect.objectContaining({ url: href }),
      ]);
      expect(retried).toEqual([]);
      expect(remoteFetch.mock.calls.map(([address, init]) => [address, init?.method])).toEqual([
        [`${remoteUrl}/ping`, "GET"],
      ]);
      expect(local.data.stats).toMatchObject({ sent: 0, failed: 1 });
      expect(notices).toEqual([expect.objectContaining({ message: t("notify.deliveryUncertainKept") })]);
    } finally {
      remoteFetch.mockRestore();
    }
  });

  test("a browser POST response is not cancelled or replayed", async () => {
    const details = { ...request("main_frame", href), method: "POST", requestBody: { formData: { id: ["42"] } } };
    onBeforeRequest.emit(details);
    headers(details, attachment);
    await decideDownload(download(href, href, PAGE), "cold filename");
    expect(cancelled).toEqual([]);
    expect(sent).toEqual([]);
    expect(retried).toEqual([]);
  });

  test("a failed attempt at the same address does not hide the retry that downloads", async () => {
    await currentPolicy();
    await loadServiceWorkerScopes();
    const failed = request("main_frame", file, `failed-${seq}`);
    onBeforeRequest.emit(failed);
    onCompleted.emit({ ...failed, statusCode: 503 });
    const retry = request("main_frame", file);
    onBeforeRequest.emit(retry);
    headers(retry, attachment);
    await decideDownload(download(file), "warm filename");
    expect(sent).toMatchObject([{ url: file, origin: "intercept" }]);
  });

  test("a lost native batch chunk remains unknown after an earlier chunk succeeded", async () => {
    nativeBatchReplies = [{ success: true }, lostReply];
    const items = Array.from({ length: 2_001 }, (_, id) => ({ url: `https://press.test/item/${id}` }));
    expect(await sendBatchDownloadRequest(items, "local")).toMatchObject({
      success: false, deliveryUncertain: true, skippedBatchItems: 1, channel: "local",
    });
    expect(nativeFrames.map((frame) => frame.action)).toEqual(["batch_download", "batch_download"]);
  });

  test("a definite native partial batch preserves acceptance and counts both unsent tails", async () => {
    const receipt = {
      taskIds: ["known", ...Array(999).fill(null)], accepted: 1, createdCount: 1, creationUnknown: 0,
      rejected: 1, unknown: 0, unattempted: 998, unsafeToReplay: true,
      dispatchedCount: 1, failedCount: 1, uncertainCount: 0, pendingCount: 0,
    };
    nativeBatchReplies = [{ success: false, message: "app_not_running", data: receipt }];
    const urls = Array.from({ length: 1_001 }, (_, id) => `https://press.test/item/${id}`);

    const result = await downloadManualUrls(urls, undefined, undefined, "local");
    expect(result).toMatchObject({
      success: false, acceptedBatchItems: 1, skippedBatchItems: 999, failedCount: 1000,
    });
    expect(result.deliveryUncertain).toBeUndefined();
    expect(result.message).toContain(t("notify.batchSentDetail", { count: "1" }));
    expect(result.message).toContain(t("notify.batchNotSubmitted", { count: "999" }));
    expect(result.message).toContain("app_not_running");
    expect(nativeFrames.map((frame) => frame.action).filter((action) => action !== "warmup"))
      .toEqual(["batch_download"]);
    expect(notices).toEqual([expect.objectContaining({ message: result.message })]);
  });

  test.each([3, 2_002])("a quiet partial receipt reports only the unsent outer tail (%s links)", async (count) => {
    const chunkSize = count === 3 ? count : 1_000;
    const receipt = {
      quiet: true, taskIds: ["known"], accepted: 1, createdCount: 1, creationUnknown: 0,
      rejected: 1, unknown: 0, unattempted: chunkSize - 2, unsafeToReplay: true,
    };
    const failure = { ...rejection, data: receipt };
    nativeBatchReplies = count === 3 ? [failure] : [{ success: true, data: { quiet: true } }, failure];
    const urls = Array.from({ length: count }, (_, id) => `https://press.test/quiet/${id}`);

    const result = await downloadManualUrls(urls, undefined, undefined, "local");
    expect(result.success).toBe(false);
    expect(result.message).toContain(t("notify.batchSentDetail", { count: count === 3 ? "1" : "1001" }));
    expect(result.message).toContain(t("notify.batchNotSubmitted", { count: String(chunkSize - 2 + (count === 3 ? 0 : 2)) }));
    expect(notices).toEqual(count === 3 ? [] : [
      expect.objectContaining({ message: t("notify.batchNotSubmitted", { count: "2" }) }),
    ]);
  });

  test("a rejected first batch reports its reason separately from the unsent tail", async () => {
    sync.data.settings = { ...sync.data.settings as object, notifyLocalTask: false };
    nativeBatchReplies = [{ ...rejection, data: { quiet: true } }];
    const urls = Array.from({ length: 1_001 }, (_, id) => `https://press.test/download/${id}`);
    const result = await downloadManualUrls(urls, undefined, undefined, "local");

    expect(result.success).toBe(false);
    expect(result.message).toContain(rejection.message);
    expect(result.message).toContain(t("notify.batchNotSubmitted", { count: "1" }));
    expect(nativeFrames.filter((frame) => frame.action === "batch_download").map((frame) => frame.items)).toEqual([
      urls.slice(0, 1_000).map((url) => expect.objectContaining({ url })),
    ]);
    expect(notices).toEqual([expect.objectContaining({ message: t("notify.batchNotSubmitted", { count: "1" }) })]);
  });

  // Use tail counts distinct from the other quiet-receipt cases; notifications deduplicate identical text.
  test.each([false, true].flatMap((unknown) => [5, 1002].map((count) => [unknown, count] as const)))(
    "the browser reports skipped links after a failed native chunk (unknown=%s, links=%s)",
    async (unknown, count) => {
      sync.data.settings = { ...sync.data.settings as object, notifyLocalTask: false };
      nativeBatchReplies = [
        { success: true, data: { quiet: true } },
        unknown ? lostReply : { ...rejection, data: { quiet: true } },
      ];
      const query = "x".repeat(360 * 1024);
      const urls = [1, 2, 3].map((id) => `https://press.test/item/${id}?${query}`);
      for (let id = 3; id < count; id++) urls.push(`https://press.test/short/${id}`);
      const skipped = t("notify.batchNotSubmitted", { count: String(count - 2) });
      const failure = unknown ? t("notify.deliveryUncertainDetail") : rejection.message;

      const result = await downloadManualUrls(urls, undefined, undefined, "local");
      expect(result.success).toBe(false);
      expect(result.message).toContain(skipped);
      expect(result.message).toContain(failure);
      expect(Boolean(result.deliveryUncertain)).toBe(unknown);
      expect(nativeFrames.filter((frame) => frame.action === "batch_download")).toHaveLength(2);
      expect(notices).toEqual([expect.objectContaining({ message: unknown ? result.message : skipped })]);
    },
  );

  const rejectedHttpReceipt = {
    taskIds: [], accepted: 0, createdCount: 0, creationUnknown: 0,
    rejected: 1, unknown: 0, unattempted: 0,
  };
  test.each([
    ["legacy refusal", { ...rejection, code: "queue_full" }, true],
    ["confirmed receipt", { ...rejection, data: rejectedHttpReceipt }, true],
    ["incomplete receipt", { ...rejection, data: { ...rejectedHttpReceipt, rejected: 0 } }, false],
    ["legacy uncertainty", lostReply, false],
    ["unknown receipt", { ...rejection, data: { ...rejectedHttpReceipt, rejected: 0, unknown: 1 } }, false],
  ] as const)("without reject fallback, only a definite remote rejection cancels the browser download (%s)", async (_case, reply, definite) => {
    useWireDelivery = true;
    sync.data.settings = { ...sync.data.settings as object, fallbackOnReject: false, notifyRemoteTask: false };
    const remoteUrl = "https://remote.test";
    const remoteToken = "test-token";
    local.data[REMOTE_SETTINGS_KEY] = {
      remoteUrl, remoteToken, remoteMode: "always",
      remoteVerified: new Bun.CryptoHasher("sha256")
        .update(JSON.stringify([remoteUrl, remoteToken])).digest("hex"),
    };
    const remoteFetch = spyOn(globalThis, "fetch").mockImplementation(async (address) =>
      String(address).endsWith("/ping")
        ? Response.json({ message: "pong" })
        : Response.json(reply, { status: 503 }));
    try {
      expect(await effectiveRemoteMode()).toBe("always");
      const details = request("main_frame", href);
      onBeforeRequest.emit(details);
      headers(details, attachment);
      const item = download(href);
      searched = item;
      onDeterminingFilename.emit(item, () => {});
      await drain();

      expect(cancelled).toEqual(definite ? [item.id] : []);
      expect(remoteFetch.mock.calls.map(([address, init]) => [address, init?.method])).toEqual([
        [`${remoteUrl}/download`, "POST"],
        ...(!definite ? [[`${remoteUrl}/ping`, "GET"]] : []),
      ]);
      expect(nativeFrames).toEqual([]);
      expect(retried).toEqual([]);
    } finally {
      remoteFetch.mockRestore();
    }
  });

  test.each([false, true])("a lost remote HTTP batch stays unknown (mixed delivery=%s)", async (mixed) => {
    const items = [{ url: href }, { url: file }];
    const remote = { remoteUrl: "https://remote.test", remoteToken: "test-token" };
    const remoteFetch = spyOn(globalThis, "fetch").mockImplementation(async (input) =>
      String(input).endsWith("/download/batch")
        ? Response.json(lostReply, { status: 503 })
        : Response.json({ success: true }));
    try {
      expect(await sendBatchDownloadRequest(
        mixed ? [...items, { url: PAGE, filename: "page.txt" }] : items,
        remote,
      )).toMatchObject({ success: false, deliveryUncertain: true, channel: "remote" });
      expect(remoteFetch.mock.calls.map(([url]) => url).sort()).toEqual([
        ...(mixed ? [`${remote.remoteUrl}/download`] : []),
        `${remote.remoteUrl}/download/batch`,
      ]);
    } finally {
      remoteFetch.mockRestore();
    }
  });

  test("a confirmed partial HTTP batch keeps counts and prohibits replay without marking delivery uncertain", async () => {
    const items = [{ url: href }, { url: file }, { url: "https://press.test/untouched.zip" }];
    const remote = { remoteUrl: "https://remote.test", remoteToken: "test-token" };
    const receipt = {
      taskIds: ["known"], accepted: 1, createdCount: 1, creationUnknown: 0,
      rejected: 1, unknown: 0, unattempted: 1, unsafeToReplay: true,
    };
    const remoteFetch = spyOn(globalThis, "fetch").mockImplementation(async (input) =>
      String(input).endsWith("/download/batch")
        ? Response.json({ ...rejection, data: receipt }, { status: 503 })
        : Response.json({ success: true }));
    try {
      const result = await sendBatchDownloadRequest([...items, { url: PAGE, filename: "page.txt" }], remote);
      expect(result).toMatchObject({
        success: false, unsafeToReplay: true, acceptedBatchItems: 2, skippedBatchItems: 1,
        message: rejection.message, captureReceipt: receipt, channel: "remote",
      });
      expect(result.deliveryUncertain).toBeUndefined();
    } finally {
      remoteFetch.mockRestore();
    }
  });

  test("a cold Chromium worker binds an other link before policy loads, including an inline response after redirect", async () => {
    const releasePolicy = holdPolicies();
    const subframeReply = click(href, 2);
    const reply = click();
    const unrelated = request("other", "https://press.test/favicon", `unrelated-${seq}`);
    onBeforeRequest.emit(unrelated);
    onBeforeRedirect.emit({ ...unrelated, statusCode: 302, redirectUrl: href } as Redirect);
    const unrelatedFinal = { ...unrelated, url: href };
    onBeforeRequest.emit(unrelatedFinal);
    headers(unrelatedFinal, [{ name: "Content-Type", value: "image/x-icon" }]);
    const subframe = { ...request("other", href, `subframe-${seq}`), frameId: 2 };
    onBeforeRequest.emit(subframe);
    headers(subframe, [{ name: "Content-Type", value: "text/html" }]);
    const first = request("other", href);
    onBeforeRequest.emit(first);
    onBeforeRedirect.emit({ ...first, statusCode: 302, redirectUrl: file } as Redirect);
    const last = request("other", file);
    onBeforeRequest.emit(last);
    headers(last, [
      { name: "Content-Type", value: "text/plain" },
      { name: "Content-Disposition", value: "attachment; filename=official-notice.txt" },
    ]);
    const item = download(href, file, PAGE);
    searched = item;
    const suggest = mock(() => {});
    onDeterminingFilename.emit(item, suggest);
    expect(browserDownloadSource.peekDownloadPage(href, file, undefined, item.startTime)).toBeUndefined();
    expect(downloadNameHints.takeDownload(href, file, PAGE, item.startTime)).toBeUndefined();

    releasePolicy();
    expect(await subframeReply).toEqual({ ok: false });
    expect(await reply).toEqual({ ok: true });
    await drain();
    expect(cancelled).toEqual([item.id]);
    expect(sent).toMatchObject([{
      url: file, filename: "official-notice.txt", referrer: PAGE,
      nameHints: { linkText: "December notice", pageTitle: "Announcements" },
      browserSource: { pageUrl: PAGE, firstUrl: href },
    }]);
  });

  test.each(["before disabling", "while disabled", "while disabled with invalidated settings"])(
    "redirect overflow %s does not suppress a new click after re-enabling",
    async (phase) => {
      async function setEnabled(enabled: boolean) {
        sync.data.settings = { ...sync.data.settings as object, enabled };
        onChanged.emit({ settings: {} }, "sync");
        setInterceptListenersActive((await getCachedSettings()).enabled);
      }

      await currentPolicy();
      if (phase !== "before disabling") await setEnabled(false);
      if (phase === "while disabled with invalidated settings") onChanged.emit({ settings: {} }, "sync");
      for (let i = 0; i < 65; i++) {
        const details = request("other", "https://press.test/redirect", `redirect-${seq}-${i}`);
        onBeforeRedirect.emit({ ...details, statusCode: 302, redirectUrl: file } as Redirect);
      }
      if (phase === "before disabling") await setEnabled(false);
      await setEnabled(true);

      expect(await click()).toEqual({ ok: true });
      const details = request("other", href);
      onBeforeRequest.emit(details);
      headers(details, [{ name: "Content-Type", value: "text/plain" }]);
      searched = download(href, href, PAGE);
      onDeterminingFilename.emit(searched, () => {});
      await drain();
      expect(sent).toMatchObject([{
        url: href,
        nameHints: { linkText: "December notice", pageTitle: "Announcements" },
      }]);
    },
  );

  test.each(["disabled", "source excluded", "target excluded"])(
    "cold click is not exposed when %s",
    async (policy) => {
      const releasePolicy = holdPolicies();
      const url = policy === "target excluded" ? file : href;
      if (policy === "disabled") sync.data.settings = { ...sync.data.settings as object, enabled: false };
      if (policy !== "disabled") {
        local.data[profilesKey] = { [new URL(policy === "target excluded" ? url : PAGE).hostname]: { intercept: "never" } };
      }
      const reply = click(url);
      const details = request("main_frame", url);
      onBeforeRequest.emit(details);
      headers(details, [{ name: "Content-Type", value: "application/octet-stream" }]);
      const item = download(url, url, PAGE);
      releasePolicy();
      expect(await reply).toEqual({ ok: false });
      expect(browserDownloadSource.peekDownloadPage(url, url, undefined, item.startTime)).toBeUndefined();
      expect(downloadNameHints.takeDownload(url, url, PAGE, item.startTime)).toBeUndefined();
    },
  );

  test.each(["A: recovered source", "B: recovered source", "A: known tab", "B: known referrer"])(
    "fallback preserves a site exclusion through a late filename event (%s)",
    async (path) => {
      const recovered = path.endsWith("recovered source");
      const type = path.startsWith("A") ? "main_frame" : "other";
      const details = request(type, file);
      const excludedTab = path.endsWith("known tab");
      if (recovered) {
        await currentPolicy();
        syncTabPageUrl(seq, PAGE, "document");
        expect(await click(file)).toEqual({ ok: true });
        onBeforeRequest.emit(details);
      }
      local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
      onChanged.emit({ [profilesKey]: {} }, "local");
      await currentPolicy();
      syncTabPageUrl(seq, excludedTab ? PAGE : "https://different.test/", "document");
      if (!recovered) onBeforeRequest.emit(details);
      headers(details, [{ name: "Content-Type", value: "application/octet-stream" }]);
      const item = download(file);
      searched = path.endsWith("known referrer") ? { ...item, referrer: PAGE } : item;
      if (recovered) {
        expect(browserDownloadSource.peekDownloadPage(file, file, undefined, item.startTime)).toBe(PAGE);
      }
      onCreated.emit(item);
      await drain();
      expect(cancelled).toEqual([]);

      const suggest = mock(() => {});
      onDeterminingFilename.emit(item, suggest);
      await drain();
      expect(suggest).toHaveBeenCalledTimes(1);
      expect(cancelled).toEqual([]);
      expect(sent).toEqual([]);
    },
  );

  test.each(["fallback", "filename"])("a slow cross-origin attachment respects the source site's exclusion (%s)", async (path) => {
    local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
    await currentPolicy();
    syncTabPageUrl(seq, PAGE, "document");

    let now = Date.now();
    const clock = spyOn(Date, "now").mockImplementation(() => now);
    try {
      const details = request("main_frame", file);
      onBeforeRequest.emit(details);
      now += 61_000;
      browserDownloadSource.pruneExpired();
      headers(details, [{ name: "Content-Disposition", value: "attachment; filename=notice.txt" }]);
      onCompleted.emit(details);

      const item = { ...download(file), startTime: new Date(now).toISOString() };
      searched = item;
      const suggest = mock(() => {});
      if (path === "fallback") onCreated.emit(item);
      else onDeterminingFilename.emit(item, suggest);
      await drain();

      if (path === "filename") expect(suggest).toHaveBeenCalledTimes(1);
      expect(cancelled).toEqual([]);
      expect(sent).toEqual([]);
    } finally {
      clock.mockRestore();
    }
  });

  test.each(paths.flatMap((path) => ["first", "last", "neither"].map((excluded) => [path, excluded] as const)))(
    "a redirect without source policy respects either download host (%s, excluded: %s)",
    async (path, excluded) => {
      local.data[profilesKey] = {
        "mirror.test": { intercept: excluded === "first" ? "never" : "always" },
        "cdn.test": { intercept: excluded === "last" ? "never" : "always" },
      };
      await currentPolicy();
      await loadServiceWorkerScopes();
      // A network response can be matched without a click, initiator or tab policy record.
      const first = `https://mirror.test/download/${seq}`;
      const id = `unattributed-${seq}`;
      const now = Date.now();
      requestRecordCache.record(id, first, "GET", undefined, now);
      requestRecordCache.redirect(id, first, file, "GET", 302, now);
      requestRecordCache.record(id, file, "GET", undefined, now);
      requestRecordCache.recordHeaders(id, file, "GET", { cookies: "", headers: {}, ts: now, navigationPreload: false });
      requestRecordCache.recordResponse(id, file, "GET", now, undefined, now);
      const item = download(first, file);
      await decideDownload(item, path);
      expect(cancelled).toEqual(excluded === "neither" ? [item.id] : []);
      expect(sent.map((input) => input.url)).toEqual(excluded === "neither" ? [file] : []);
    },
  );

  test.each(paths.flatMap((path) => [false, true].map((excludeZip) => [path, excludeZip] as const)))(
    "the final redirect suffix is checked on an always-intercept host (%s, exclude zip: %s)",
    async (path, excludeZip) => {
      sync.data.settings = { ...sync.data.settings as object, interceptMode: "smart", excludeExtensions: excludeZip ? [".zip"] : [] };
      local.data[profilesKey] = { "cdn.test": { intercept: "always" } };
      await currentPolicy();
      await loadServiceWorkerScopes();

      const first = `https://mirror.test/download?case=${seq}`;
      const last = `https://cdn.test/report.zip?case=${seq}`;
      const id = `report-${seq}`;
      const now = Date.now();
      requestRecordCache.record(id, first, "GET", undefined, now);
      requestRecordCache.redirect(id, first, last, "GET", 302, now);
      requestRecordCache.record(id, last, "GET", undefined, now);
      requestRecordCache.recordHeaders(id, last, "GET", { cookies: "", headers: {}, ts: now, navigationPreload: false });
      requestRecordCache.recordResponse(id, last, "GET", now, undefined, now);
      const item = { ...download(first, last), filename: "report.txt" };
      await decideDownload(item, path);

      expect(cancelled).toEqual(excludeZip ? [] : [item.id]);
      expect(sent.map(({ url, filename }) => ({ url, filename }))).toEqual(excludeZip ? [] : [{ url: last, filename: "report.txt" }]);
    },
  );

  const longAttachmentPaths = process.env.FIREFOX ? ["onCreated"] as const : paths;
  test.each(longAttachmentPaths)(
    `${process.env.FIREFOX ? "Firefox" : "Chromium"} keeps Never intercept for a long attachment redirect without Referer (%s)`,
    async (path) => {
      local.data[profilesKey] = { "press.test": { intercept: "never" } };
      await currentPolicy();
      await loadServiceWorkerScopes();
      syncTabPageUrl(seq, PAGE, "document");

      const finalUrl = `${file}?token=${"x".repeat(8_192)}`;
      const first = request("main_frame", `https://mirror.test/download/${seq}`);
      const last = { ...first, url: finalUrl };
      onBeforeRequest.emit(first);
      onBeforeRedirect.emit({ ...first, statusCode: 302, redirectUrl: finalUrl } as Redirect);
      onBeforeRequest.emit(last);
      headers(last, [{ name: "Content-Disposition", value: "attachment; filename=notice.txt" }]);
      onCompleted.emit(last);
      syncTabPageUrl(seq, "https://different.test/", "document");

      const item = process.env.FIREFOX ? download(finalUrl) : download(first.url, finalUrl);
      await decideDownload(item, path);
      expect(cancelled).toEqual([]);
      expect(sent).toEqual([]);
    },
  );

  test.each(["onCreated", "filename"])(
    "an attachment keeps its original Never intercept policy under unrelated response pressure (%s)",
    async (path) => {
      local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
      await currentPolicy();
      syncTabPageUrl(seq, PAGE, "document");
      const details = request("main_frame", file);
      onBeforeRequest.emit(details);
      headers(details, [{ name: "Content-Disposition", value: "attachment; filename=notice.txt" }]);
      const item = download(file);
      syncTabPageUrl(seq, "https://different.test/", "document");
      for (let i = 0; i < 80; i++) {
        const other = request("other", `https://busy.test/${seq}/${i}`, `noise-${seq}-${i}`);
        onBeforeRequest.emit(other);
        headers(other);
      }

      searched = item;
      const suggest = mock(() => {});
      if (path === "filename") onDeterminingFilename.emit(item, suggest);
      else onCreated.emit(item);
      await drain();

      if (path === "filename") expect(suggest).toHaveBeenCalledTimes(1);
      expect(cancelled).toEqual([]);
      expect(sent).toEqual([]);
    },
  );

  test.each(paths)("a failed navigation cannot hide its no-Referer retry's exclusion (%s)", async (path) => {
    local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
    await currentPolicy();
    await loadServiceWorkerScopes();
    syncTabPageUrl(seq, PAGE, "document");

    let now = Date.now();
    const clock = spyOn(Date, "now").mockImplementation(() => now);
    try {
      const failed = request("main_frame", file, `failed-${seq}`);
      onBeforeRequest.emit(failed);
      now += 10;
      onErrorOccurred.emit(failed);
      now += 10;

      const retry = request("main_frame", file);
      onBeforeRequest.emit(retry);
      headers(retry, attachment);
      onCompleted.emit(retry);

      await decideDownload({ ...download(file), startTime: new Date(now).toISOString() }, path);
      expect(cancelled).toEqual([]);
      expect(sent).toEqual([]);
    } finally {
      clock.mockRestore();
    }
  });

  test.each(paths)("a redirected attachment keeps its policy through pre-header provenance pressure (%s)", async (path) => {
    local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
    await currentPolicy();
    await loadServiceWorkerScopes();
    syncTabPageUrl(seq, PAGE, "document");

    const now = Date.now();
    const clock = spyOn(Date, "now").mockImplementation(() => now);
    try {
      const original = `https://cdn.test/get/${seq}`;
      const details = request("main_frame", original);
      onBeforeRequest.emit(details);
      syncTabPageUrl(seq, "https://different.test/", "document");
      for (let i = 0; i < 300; i++) {
        const other = request("other", `https://busy.test/${seq}/${i}`, `noise-${seq}-${i}`);
        onBeforeRequest.emit(other);
        headers(other);
      }

      onBeforeRedirect.emit({ ...details, statusCode: 302, redirectUrl: file } as Redirect);
      const redirected = { ...details, url: file };
      onBeforeRequest.emit(redirected);
      headers(redirected, attachment);
      onCompleted.emit(redirected);

      const item = { ...download(original, file), startTime: new Date(now).toISOString() };
      await decideDownload(item, path);
      expect(cancelled).toEqual([]);
      expect(sent).toEqual([]);
    } finally {
      clock.mockRestore();
    }
  });

  test.each(paths)("successive no-Referer attachments respect Never intercept (%s)", async (path) => {
    local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
    await currentPolicy();
    await loadServiceWorkerScopes();
    syncTabPageUrl(seq, PAGE, "document");

    let now = Date.now();
    const clock = spyOn(Date, "now").mockImplementation(() => now);
    try {
      for (let i = 0; i < 3; i++) {
        const details = request("main_frame", file, `repeat-${seq}-${i}`);
        onBeforeRequest.emit(details);
        headers(details, attachment);
        onCompleted.emit(details);
        if (i === 1) {
          // Even when only the policy join survives, releasing it must not poison the repeat.
          for (let j = 0; j < 80; j++) headers(request("other", `https://busy.test/${seq}/${j}`, `noise-${seq}-${j}`));
        }
        const item = { ...download(file), id: 10_000 + seq * 10 + i, startTime: new Date(now).toISOString() };
        await decideDownload(item, path);
        expect(cancelled).toEqual([]);
        expect(sent).toEqual([]);
        now += 100;
      }
    } finally {
      clock.mockRestore();
    }
  });

  test.each(paths.flatMap((path) => [false, true].map((responded) => [path, responded] as const)))(
    "same-origin no-Referer attachments keep Never intercept under response pressure (%s, second response=%s)",
    async (path, responded) => {
      local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
      await currentPolicy();
      await loadServiceWorkerScopes();

      const first = request("main_frame", file);
      const second = { ...request("main_frame", file, `second-${seq}`), tabId: 1_000 + seq };
      syncTabPageUrl(first.tabId, PAGE, "document");
      syncTabPageUrl(second.tabId, `${PAGE}&tab=second`, "document");
      onBeforeRequest.emit(first);
      onBeforeRequest.emit(second);
      headers(first, attachment);
      if (responded) headers(second, attachment);
      const item = download(file);
      for (let i = 0; i < 80; i++) headers(request("other", `https://busy.test/agreement/${seq}/${i}`, `noise-${i}`));

      await decideDownload(item, path);
      expect(cancelled).toEqual([]);
      expect(sent).toEqual([]);
    },
  );

  test.each(paths.flatMap((path) => [false, true].map((responseSeen) => [path, responseSeen] as const)))(
    "an ambiguous same-URL download cannot inherit another tab's exclusion (%s, second response=%s)",
    async (path, responseSeen) => {
      local.data[profilesKey] = { "press.test": { intercept: "never" } };
      await currentPolicy();
      await loadServiceWorkerScopes();
      const excludedTab = 1_000 + seq;
      syncTabPageUrl(excludedTab, PAGE, "document");
      const unrelated = { ...request("main_frame", file, `excluded-${seq}`), tabId: excludedTab, originUrl: PAGE };
      onBeforeRequest.emit(unrelated);
      headers(unrelated, attachment);
      for (let i = 0; i < 80; i++) {
        headers(request("other", `https://busy.test/${seq}/${i}`, `noise-${seq}-${i}`));
      }

      const allowedPage = "https://allowed.test/";
      const allowed = { ...request("other", file), originUrl: allowedPage, initiator: allowedPage };
      onBeforeRequest.emit(allowed);
      if (responseSeen) headers(allowed, [{ name: "Content-Type", value: "text/plain" }]);
      const item = { ...download(file), mime: "text/plain" };
      await decideDownload(item, path);

      expect(cancelled).toEqual(responseSeen ? [item.id] : []);
      if (responseSeen) expect(sent).toMatchObject([{ url: file, origin: "intercept", browserSource: undefined }]);
      else expect(sent).toEqual([]);
    },
  );

  test.each(paths.flatMap((path) => ["never", "always"].map((policy) => [path, policy] as const)))(
    "an originless competitor permits a possible Never without supplying provenance (%s, %s)",
    async (path, policy) => {
      local.data[profilesKey] = { "press.test": { intercept: policy } };
      await currentPolicy();
      await loadServiceWorkerScopes();
      const navigation = request("main_frame", file);
      syncTabPageUrl(navigation.tabId, PAGE, "document");
      onBeforeRequest.emit(navigation);
      const originless = {
        ...request("other", file, `originless-${seq}`), tabId: navigation.tabId + 1_000,
        originUrl: undefined, initiator: undefined,
      };
      onBeforeRequest.emit(originless);
      headers(navigation, attachment);
      headers(originless, [{ name: "Content-Type", value: "text/plain" }]);
      const item = { ...download(file), mime: "application/octet-stream" };
      await decideDownload(item, path);
      expect(cancelled).toEqual(policy === "never" ? [] : [item.id]);
      if (policy === "always") expect(sent).toMatchObject([{ url: file, browserSource: undefined }]);
      else expect(sent).toEqual([]);
    },
  );

  test.each([false, true])("only exact request evidence can force Always intercept (competing=%s)", async (competing) => {
    sync.data.settings = { enabled: true, resourceSniffing: false, interceptMode: "smart" };
    local.data[profilesKey] = { "press.test": { intercept: "always" } };
    await currentPolicy();
    await loadServiceWorkerScopes();
    const url = "https://cdn.test/page-" + seq;
    const navigation = request("main_frame", url);
    syncTabPageUrl(navigation.tabId, PAGE, "document");
    onBeforeRequest.emit(navigation);
    if (competing) {
      onBeforeRequest.emit({
        ...request("other", url, "originless-always-" + seq), tabId: navigation.tabId + 1_000,
        originUrl: undefined, initiator: undefined,
      });
    }
    headers(navigation, [
      { name: "Content-Disposition", value: "attachment" },
      { name: "Content-Type", value: "text/html" },
    ]);
    const item = { ...download(url), mime: "text/html", filename: "page.html" };
    await decideDownload(item, "onCreated");
    expect(cancelled).toEqual(competing ? [] : [item.id]);
    expect(sent).toHaveLength(competing ? 0 : 1);
  });

  if (process.env.FIREFOX) {
    test.each(["blocking ready", "cold blocking"] as const)(
      "Firefox preserves the original request host's exclusion on a final-only redirect (%s)",
      async (path) => {
        local.data[profilesKey] = { "excluded.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
        syncTabPageUrl(seq, PAGE, "document");
        await loadServiceWorkerScopes();
        if (path === "blocking ready") await currentPolicy();
        const releasePolicy = path === "cold blocking" ? holdPolicies() : undefined;

        const first = request("main_frame", `https://excluded.test/archive/${seq}`);
        onBeforeRequest.emit(first);
        onBeforeRedirect.emit({ ...first, statusCode: 302, redirectUrl: file } as Redirect);
        const last = { ...first, url: file };
        onBeforeRequest.emit(last);
        expect(headers(last, attachment)).toBeUndefined();
        releasePolicy?.();

        const item = download(file, file, PAGE);
        delete item.finalUrl;
        await decideDownload(item, "onCreated");
        expect(cancelled).toEqual([]);
        expect(sent).toEqual([]);
      },
    );

    test.each(["onCreated"] as const)(
      "Firefox final-only redirect keeps the click's filename suggestions and browser source (%s)",
      async (path) => {
        syncTabPageUrl(seq, PAGE, "document");
        expect(await click()).toEqual({ ok: true });
        const releasePolicy = holdPolicies();
        onChanged.emit({ settings: {} }, "sync");
        onChanged.emit({ [profilesKey]: {} }, "local");
        const first = { ...request("main_frame", href), originUrl: PAGE };
        onBeforeRequest.emit(first);
        onBeforeRedirect.emit({ ...first, statusCode: 302, redirectUrl: file } as Redirect);
        const last = { ...first, url: file };
        onBeforeRequest.emit(last);
        expect(headers(last, attachment)).toBeUndefined();
        releasePolicy();

        const item = download(file, file, PAGE);
        delete item.finalUrl;
        await decideDownload(item, path);
        expect(cancelled).toEqual([item.id]);
        expect(sent).toMatchObject([{
          url: file, referrer: PAGE,
          capturedRequest: { originalUrl: href, url: file },
          browserSource: { pageUrl: PAGE, firstUrl: href },
          nameHints: { linkText: "December notice", pageTitle: "Announcements" },
        }]);
      },
    );

    test.each(
      (["onCreated"] as const)
        .flatMap((path) => [false, true].map((competing) => [path, competing] as const)),
    )("Firefox final-only redirect applies Never intercept with a possible matching origin (%s, competing=%s)",
      async (path, competing) => {
        local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
        await loadServiceWorkerScopes();
        syncTabPageUrl(seq, PAGE, "document");
        const releasePolicy = holdPolicies();
        const first = request("main_frame", href);
        onBeforeRequest.emit(first);
        onBeforeRedirect.emit({ ...first, statusCode: 302, redirectUrl: file } as Redirect);
        const last = { ...first, url: file };
        onBeforeRequest.emit(last);
        expect(headers(last, attachment)).toBeUndefined();
        if (competing) {
          const other = { ...request("other", file, `competing-${seq}`), tabId: seq + 1000 };
          onBeforeRequest.emit(other);
        }
        releasePolicy();

        const item = download(file);
        delete item.finalUrl;
        await decideDownload(item, path);
        expect(cancelled).toEqual([]);
        expect(sent).toEqual([]);
      },
    );

    test.each(["onCreated"] as const)(
      "Firefox cold blocking defers same-origin exclusion agreement to download interception (%s)",
      async (path) => {
        local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
        await loadServiceWorkerScopes();
        const releasePolicy = holdPolicies();
        const first = request("main_frame", file);
        const second = { ...request("main_frame", file, `second-${seq}`), tabId: 1_000 + seq };
        for (const details of [first, second]) {
          syncTabPageUrl(details.tabId, `${PAGE}&tab=${details.tabId}`, "document");
          onBeforeRequest.emit(details);
          expect(headers(details, attachment)).toBeUndefined();
        }
        releasePolicy();
        await decideDownload(download(file), path);
        expect(cancelled).toEqual([]);
        expect(sent).toEqual([]);
      },
    );

    test("Firefox blocking leaves repeated exclusions to the browser but cancels the same URL from an allowed tab", async () => {
      local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
      await currentPolicy();
      await loadServiceWorkerScopes();
      syncTabPageUrl(seq, PAGE, "document");

      let now = Date.now();
      const clock = spyOn(Date, "now").mockImplementation(() => now);
      try {
        for (let i = 0; i < 2; i++) {
          const details = request("main_frame", file, `firefox-repeat-${i}`);
          onBeforeRequest.emit(details);
          expect(headers(details, attachment)).toBeUndefined();
          onCompleted.emit(details);
          const item = { ...download(file), id: 10_000 + i, startTime: new Date(now).toISOString() };
          await decideDownload(item, "onCreated");
          expect(cancelled).toEqual([]);
          expect(sent).toEqual([]);
          now += 100;
        }

        const allowedPage = "https://allowed.test/";
        const allowed = {
          ...request("main_frame", file, "firefox-allowed"),
          tabId: seq + 1_000, originUrl: allowedPage, initiator: allowedPage,
        };
        syncTabPageUrl(allowed.tabId, allowedPage, "document");
        onBeforeRequest.emit(allowed);
        expect(await headers(allowed, attachment)).toEqual({ cancel: true });
        await drain();
        expect(sent).toMatchObject([{ url: file, origin: "intercept", referrer: allowedPage }]);
        expect(cancelled).toEqual([]);
      } finally {
        clock.mockRestore();
      }
    });

    test.each([["accepts", false, { cancel: true }], ["refuses", true, {}]] as const)(
      "Firefox blocking sends a double-clicked file once and gives both clicks the same answer when FluxDown %s it",
      async (_label, refused, answer) => {
        await currentPolicy();
        await loadServiceWorkerScopes();
        useWireDelivery = refused;
        const response = [...attachment, { name: "Content-Length", value: "128" }];
        const answers = ["first", "second"].map((id) => {
          const details = request("main_frame", file, `${id}-${seq}`);
          onBeforeRequest.emit(details);
          return headers(details, response);
        });
        expect(await Promise.all(answers)).toEqual([answer, answer]);
        expect(sent).toHaveLength(1);
      },
    );

    test("Firefox blocking lets the held response continue once when FluxDown refuses it", async () => {
      await currentPolicy();
      await loadServiceWorkerScopes();
      useWireDelivery = true;
      const details = request("main_frame", file);
      onBeforeRequest.emit(details);
      expect(await headers(details, attachment)).toEqual({});
      await decideDownload(download(file), "onCreated");

      expect(sent).toHaveLength(1);
      expect(cancelled).toEqual([]);
      expect(retried).toEqual([]);
    });
  }

  test("fallback does not take over a newly revealed final URL without a matching request", async () => {
    local.data[profilesKey] = { "press.test": { intercept: "never" } };
    await currentPolicy();
    const unrelatedTab = 1000 + seq;
    syncTabPageUrl(unrelatedTab, PAGE, "document");
    const unrelated = { ...request("main_frame", file), tabId: unrelatedTab, originUrl: PAGE };
    onBeforeRequest.emit(unrelated);
    headers(unrelated, [{ name: "Content-Type", value: "application/octet-stream" }]);

    const url = `https://download.test/redirect/${seq}`;
    const item = { ...download(url), finalUrl: undefined };
    searched = { ...item, finalUrl: file };
    onCreated.emit(item);
    await drain();

    expect(cancelled).toEqual([]);
    expect(sent).toEqual([]);
  });

  test.each(paths)("a restarted worker honors Never intercept for an orphaned cross-origin response (%s)", async (path) => {
    local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
    await currentPolicy();
    await loadServiceWorkerScopes();
    const page = Promise.withResolvers<string>();
    coldTabPage = page.promise;
    // The worker missed the original request and tab restoration; it can only see the headers.
    headers({ ...request("main_frame", file), initiator: undefined }, attachment);

    const decision = decideDownload(download(`https://mirror.test/get/${seq}`, file), path);
    page.resolve(PAGE);
    await decision;
    expect(cancelled).toEqual([]);
    expect(sent).toEqual([]);
  });

  test.each(paths)("a cold worker still honors Never intercept when the cross-origin request URL is known (%s)", async (path) => {
    local.data[profilesKey] = { "press.test": { intercept: "never" }, "cdn.test": { intercept: "always" } };
    await currentPolicy();
    await loadServiceWorkerScopes();
    const page = Promise.withResolvers<string>();
    coldTabPage = page.promise;
    const details = { ...request("main_frame", file), initiator: undefined };
    onBeforeRequest.emit(details);
    headers(details, attachment);

    const decision = decideDownload(download(file), path);
    page.resolve(PAGE);
    await decision;
    expect(cancelled).toEqual([]);
    expect(sent).toEqual([]);
  });

  test.each([false, true])("a response-time tab match cannot force Always intercept (known request=%s)", async (known) => {
    sync.data.settings = { enabled: true, resourceSniffing: false, interceptMode: "smart" };
    local.data[profilesKey] = { "press.test": { intercept: "always" } };
    await currentPolicy();
    await loadServiceWorkerScopes();
    const url = `https://cdn.test/page-${seq}.html`;
    const details = { ...request("main_frame", url), initiator: undefined };
    if (known) onBeforeRequest.emit(details);
    syncTabPageUrl(seq, PAGE, "document");
    headers(details, [
      { name: "Content-Disposition", value: "attachment" },
      { name: "Content-Type", value: "text/html" },
    ]);
    await decideDownload({ ...download(url), mime: "text/html", filename: "page.html" }, "warm filename");
    expect(cancelled).toEqual([]);
    expect(sent).toEqual([]);
  });

  test.each(["canceled", "pending", "confirmed"])(
    "a %s click can join a request but cannot supply evidence without final approval",
    async (state) => {
      await currentPolicy();
      expect(await click(href, 0, false)).toEqual({ ok: true });
      // A canceled link may be followed by an independent button downloading the same URL.
      if (state === "canceled") finishClick(true);
      const details = request("other", href);
      onBeforeRequest.emit(details);
      if (state === "confirmed") finishClick(false);
      headers(details, [{ name: "Content-Type", value: "text/plain" }]);
      const item = download(href, href, PAGE);
      await decideDownload(item, "warm filename");
      expect(cancelled).toEqual([item.id]);
      expect(sent).toHaveLength(1);
      expect(sent[0].nameHints).toEqual(state === "confirmed"
        ? { linkText: "December notice", pageTitle: "Announcements" }
        : undefined);
      expect(sent[0].browserSource).toEqual(state === "confirmed" ? { pageUrl: PAGE } : undefined);
    },
  );

  test.each([false, true])("an unlisted main-frame download MIME participates in name matching (competing=%s)", async (competing) => {
    const url = `https://cdn.test/archive-${seq}.rar`;
    expect(await click(url)).toEqual({ ok: true });
    const labeled = request("main_frame", url);
    onBeforeRequest.emit(labeled);
    const rar = [{ name: "Content-Type", value: "application/vnd.rar" }];
    if (competing) {
      headers(labeled, attachment);
      const unlabeled = { ...labeled, requestId: `unlabeled-${seq}`, tabId: seq + 1_000 };
      onBeforeRequest.emit(unlabeled);
      headers(unlabeled, rar);
    } else {
      headers(labeled, rar);
    }
    const item = { ...download(url, url, PAGE), mime: "application/vnd.rar", filename: "archive.rar" };
    await decideDownload(item, "warm filename");
    expect(cancelled).toEqual([item.id]);
    expect(sent).toHaveLength(1);
    expect(sent[0].nameHints).toEqual(competing ? undefined : { linkText: "December notice", pageTitle: "Announcements" });
  });
}
