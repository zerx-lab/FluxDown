import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import type { NmhPortLike } from "@/utils/nmh-dedicated";
import { createStorageArea } from "@/utils/storage-mock.test-util";

/** 共享端口上的请求（`nmhCall`）与专用端口上的连接（`connectNative`）分别记录。 */
const sharedCalls: Array<{ action: string; payload: unknown; timeoutMs: number | undefined }> = [];
const connections: Array<{ name: string; port: NmhPortLike & { sent: Array<Record<string, unknown>>; reply(data: object): void } }> = [];
let sharedReply: { success: boolean; message?: string; data?: unknown } = { success: true };

let restoreNmhCall: () => void;
let onSent: (() => void) | undefined;
mock.module("wxt/browser", () => ({
  browser: {
    storage: { local: createStorageArea(), sync: createStorageArea() }, runtime: {},
    cookies: {
      getAllCookieStores: async () => [{ id: "0", tabIds: [7] }],
      getAll: async ({ url }: { url: string }) => url.includes("youtube.com")
        ? [{ name: "LOGIN_INFO", value: "login" }, { name: "SAPISID", value: "secret" }]
        : [],
    },
  },
}));

function connectNative(name: string) {
  const messageListeners: Array<(m: unknown) => void> = [];
  const port = {
    sent: [] as Array<Record<string, unknown>>,
    postMessage(message: unknown) {
      port.sent.push(message as Record<string, unknown>);
      onSent?.();
    },
    disconnect() {},
    onMessage: { addListener: (l: (m: unknown) => void) => void messageListeners.push(l) },
    onDisconnect: { addListener: () => {} },
    reply(data: object) {
      const msgId = port.sent.at(-1)?.msg_id;
      for (const l of messageListeners) l({ success: true, msg_id: msgId, data });
    },
  };
  connections.push({ name, port });
  return port;
}

const { browser } = await import("wxt/browser");
const host = await import("./host");
const { YoutubePreviewCache } = await import("./youtube-preview");
const nativeMessaging = await import("@/utils/native-messaging");
let restoreConnectNative: () => void;

beforeEach(() => {
  // Other test files can replace the process-wide browser mock at load time.
  const runtime = browser.runtime;
  const previous = runtime.connectNative;
  Object.assign(runtime, { connectNative });
  restoreConnectNative = () => Object.assign(runtime, { connectNative: previous });
  sharedCalls.length = 0;
  connections.length = 0;
  sharedReply = { success: true };
  const call = spyOn(nativeMessaging, "nmhCall").mockImplementation(async (action, payload, timeoutMs) => {
    sharedCalls.push({ action, payload, timeoutMs });
    return sharedReply;
  });
  restoreNmhCall = () => call.mockRestore();
});

afterEach(() => {
  restoreNmhCall();
  restoreConnectNative();
});

test("an old app never receives a download; supported previews use a dedicated port", async () => {
  const previous = browser.runtime.getPlatformInfo;
  Object.assign(browser.runtime, { getPlatformInfo: async () => ({ os: "mac" }) });
  const url = "https://www.youtube.com/watch?v=abcdefghijk&fluxdown_quality=preview";
  try {
    sharedReply = { success: true, data: { protocol: 2, actions: [] } };
    expect(await host.resolvePreview(7, url)).toEqual({ ok: false, reason: "unsupported" });
    const caps = { protocol: 2, actions: ["resolve_preview"] };
    sharedReply = { success: true, data: { ...caps, resolvers: [] } };
    expect(await host.resolvePreview(7, url)).toEqual({ ok: false, reason: "plugin" });
    expect(connections).toHaveLength(0);
    const resolver = { identity: "fluxdown@youtube-down", enabled: true, loaded: true };
    sharedReply = { success: true, data: { ...caps, resolvers: [resolver] } };
    const sent = Promise.withResolvers<void>();
    onSent = sent.resolve;
    const pending = host.resolvePreview(7, url);
    await Promise.race([sent.promise, pending]);
    expect(sharedCalls.map(call => call.action)).toEqual(["capabilities", "capabilities", "capabilities"]);
    const port = connections[0].port;
    expect(port.sent).toEqual([{
      action: "resolve_preview", msg_id: expect.any(Number), url,
      cookies: "LOGIN_INFO=login; SAPISID=secret", referrer: url, userAgent: expect.any(String),
    }]);
    const variants = [{ id: "720", label: "720p", size: 1200 }];
    port.reply({ pluginId: resolver.identity, name: "Video", items: [{ id: "abcdefghijk", variants }] });
    const result = { ok: true, preview: { videoId: "abcdefghijk", title: "Video", variants } };
    expect(await pending).toEqual(result);
    // 刷新会换元素和页面参数，画质仍属于同一视频，但插件停用后不可再读。
    expect(await host.resolvePreview(7, "https://www.youtube.com/watch?v=abcdefghijk&t=3")).toEqual(result);
    expect(port.sent).toHaveLength(1);
    resolver.enabled = false;
    expect(await host.resolvePreview(7, url)).toEqual({ ok: false, reason: "plugin" });
  } finally {
    onSent = undefined;
    Object.assign(browser.runtime, { getPlatformInfo: previous });
  }
});

describe("YouTube preview across reloads", () => {
  const id = "abcdefghijk";
  const scope = "local:test:1";
  const video = { id: "1080", label: "1080p", size: 3000 };
  const manifest = {
    name: "Video", pluginId: "fluxdown@youtube-down", sourceUrl: "private",
    items: [{ id, variants: [{ ...video, url: "private" }] }],
  };
  const success = { ok: true, preview: { videoId: id, title: "Video", variants: [video] } };

  test("refresh joins an active request; a restarted worker restores only display data without extending its TTL", async () => {
    let now = 1000;
    const session = createStorageArea();
    const cache = new YoutubePreviewCache(session, () => now);
    const load = mock(async () => manifest);
    const first = cache.get(7, scope, id, load);
    const reload = cache.get(7, scope, id, load);
    expect(await Promise.all([first, reload])).toEqual([success, success]);
    expect(JSON.stringify(session.data)).not.toContain("private");
    const restarted = new YoutubePreviewCache(session, () => now);
    now += 299_999;
    expect(await restarted.get(7, scope, id, load)).toEqual(success);
    expect(load).toHaveBeenCalledTimes(1);
    now++;
    const denied = async () => ({ error: "YouTube 要求验证「不是机器人」 private" });
    expect(await restarted.get(7, scope, id, denied)).toEqual({ ok: false, reason: "verification" });
    expect(await restarted.get(7, scope, id, load)).toEqual(success);
    expect(load).toHaveBeenCalledTimes(2);
  });

  test("another tab, video or host never receives the previous options", async () => {
    const cache = new YoutubePreviewCache(createStorageArea());
    expect(await cache.get(7, scope, id, async () => manifest)).toEqual(success);
    const failed = async () => ({ error: "视频受限" });
    const restricted = { ok: false, reason: "restricted" };
    expect(await cache.get(8, scope, id, failed)).toEqual(restricted);
    expect(await cache.get(7, scope, "12345678901", failed)).toEqual(restricted);
    expect(await cache.get(7, "remote:other", id, async () => null)).toEqual({ ok: false, reason: "remote" });
    expect(await cache.get(7, "local:test:2", id, failed)).toEqual(restricted);
  });

  test("closing the tab does not cache or recreate a late result", async () => {
    const session = createStorageArea();
    const cache = new YoutubePreviewCache(session);
    const response = Promise.withResolvers<unknown>();
    const started = Promise.withResolvers<void>();
    const pending = cache.get(7, scope, id, () => {
      started.resolve();
      return response.promise;
    });
    await started.promise;
    cache.forget(7);
    response.resolve(manifest);
    expect(await pending).toEqual(success);
    expect(session.data).toEqual({});
  });

  test("a transport failure or invalid reply never blocks a real retry without session storage", async () => {
    const cache = new YoutubePreviewCache(undefined);
    const failed = { ok: false, reason: "failed" };
    expect(await cache.get(7, scope, id, async () => { throw new Error("private"); })).toEqual(failed);
    expect(await cache.get(7, scope, id, async () => ({ ...manifest, items: [null] }))).toEqual(failed);
    expect(await cache.get(7, scope, id, async () => manifest)).toEqual(success);
    expect(await cache.get(7, scope, id, async () => null)).toEqual(success);
  });
});

describe("plugin invoke", () => {
  test("never uses the shared NMH port: it opens a dedicated connectNative port per plugin", async () => {
    const first = host.invokePlugin("a@x", "resolve", { id: 1 }, "https://p.test/");
    const other = host.invokePlugin("b@x", "resolve", undefined, "https://p.test/");
    expect(sharedCalls).toHaveLength(0);
    expect(connections.map((c) => c.name)).toEqual(["com.fluxdown.nmh", "com.fluxdown.nmh"]);
    expect(connections[0].port.sent[0]).toMatchObject({
      action: "plugin_invoke",
      identity: "a@x",
      name: "resolve",
      args: { id: 1 },
      pageUrl: "https://p.test/",
    });
    // undefined 的 args 以 null 发送（JSON 无 undefined）
    expect(connections[1].port.sent[0]).toMatchObject({ identity: "b@x", args: null });
    connections[0].port.reply({ value: { title: "t" } });
    connections[1].port.reply({ value: 2 });
    expect(await first).toEqual({ ok: true, value: { title: "t" } });
    expect(await other).toEqual({ ok: true, value: 2 });
    expect(sharedCalls).toHaveLength(0);
  });

  test("same plugin invocations queue on one dedicated port", async () => {
    // 池是模块级单例：用没被其它用例占用过的 identity，避免复用前一个用例留下的空闲端口。
    const a = host.invokePlugin("queue@x", "one", null, "https://p.test/");
    const b = host.invokePlugin("queue@x", "two", null, "https://p.test/");
    expect(connections).toHaveLength(1);
    expect(connections[0].port.sent).toHaveLength(1);
    connections[0].port.reply({ value: 1 });
    await a;
    expect(connections[0].port.sent).toHaveLength(2);
    connections[0].port.reply({ value: 2 });
    expect(await b).toEqual({ ok: true, value: 2 });
  });
});

describe("page script requests use the shared port", () => {
  test("fetchPageScripts / fetchPageScriptSource go through nmhCall", async () => {
    sharedReply = { success: true, data: { sequence: 2, epoch: "e", scripts: [] } };
    expect(await host.fetchPageScripts()).toEqual({ sequence: 2, epoch: "e", scripts: [] });
    sharedReply = { success: false, message: "page script too large" };
    expect(await host.fetchPageScriptSource("a@x", "one")).toEqual({ ok: false, message: "page script too large" });
    expect(sharedCalls.map((c) => c.action)).toEqual(["page_scripts", "page_script_source"]);
    expect(sharedCalls[1].payload).toEqual({ identity: "a@x", id: "one" });
    expect(connections).toHaveLength(0);
  });

  test("unreachable desktop / malformed index yields null", async () => {
    sharedReply = { success: false, message: "timeout" };
    expect(await host.fetchPageScripts()).toBeNull();
    sharedReply = { success: true, data: { nope: true } };
    expect(await host.fetchPageScripts()).toBeNull();
  });

  test("capability gate: actions must include page_scripts", () => {
    expect(host.supportsPageScripts({ protocol: 2, connected: true, actions: ["page_scripts"] })).toBe(true);
    expect(host.supportsPageScripts({ protocol: 2, connected: true, actions: [] })).toBe(false);
    expect(host.supportsPageScripts({ protocol: 1, connected: true, actions: ["page_scripts"] })).toBe(false);
    expect(host.supportsPageScripts({ protocol: 2, connected: false, actions: ["page_scripts"] })).toBe(false);
  });
});
