import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import type { NmhPortLike } from "@/utils/nmh-dedicated";
import { createStorageArea } from "@/utils/storage-mock.test-util";

/** 共享端口上的请求（`nmhCall`）与专用端口上的连接（`connectNative`）分别记录。 */
const sharedCalls: Array<{ action: string; payload: unknown; timeoutMs: number | undefined }> = [];
const connections: Array<{ name: string; port: NmhPortLike & { sent: Array<Record<string, unknown>>; reply(data: object): void } }> = [];
let sharedReply: { success: boolean; message?: string; data?: unknown } = { success: true };

let restoreNmhCall: () => void;
mock.module("wxt/browser", () => ({
  browser: { storage: { local: createStorageArea(), sync: createStorageArea() }, runtime: {} },
}));

function connectNative(name: string) {
  const messageListeners: Array<(m: unknown) => void> = [];
  const port = {
    sent: [] as Array<Record<string, unknown>>,
    postMessage(message: unknown) {
      port.sent.push(message as Record<string, unknown>);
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
