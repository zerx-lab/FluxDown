import { expect, test } from "bun:test";
import { runInNewContext } from "node:vm";

const script = await Bun.file(new URL("./fluxdown.user.js", import.meta.url)).text();
const target = "https://example.test/file.zip";

type Reply = { status: number; responseText: string; finalUrl?: string };
type Request = { url: string; data: string; onload(reply: Reply): void; onerror(error: Error): void };

function loadUserscript(replies: (Reply | undefined | "stall")[], links: string[] = []) {
  const requests: { path: string; body: { urls?: string[] } }[] = [];
  const opened: string[] = [];
  const settings = new Map<string, unknown>();
  const menus = new Map<string, () => Promise<void>>();
  const toast = Promise.withResolvers<string>();
  let pingDeadline: (() => void) | undefined;
  const window = { open: (url: string) => { opened.push(url); } };
  runInNewContext(script, {
    URL, window, location: new URL("https://example.test/"),
    document: {
      cookie: "", readyState: "loading", addEventListener() {},
      querySelectorAll: () => links.map((href) => ({ href, hasAttribute: () => false })),
    },
    console: { log() {}, warn() {} },
    setInterval() {},
    setTimeout(callback: () => void, delay: number) {
      if (delay === 1500) pingDeadline = callback;
    },
    clearTimeout() { pingDeadline = undefined; },
    GM_getValue: (key: string, fallback: unknown) => settings.get(key) ?? fallback,
    GM_setValue: (key: string, value: unknown) => settings.set(key, value),
    GM_registerMenuCommand: (name: string, run: () => Promise<void>) => menus.set(name, run),
    GM_notification: ({ text }: { text: string }) => toast.resolve(text),
    GM_xmlhttpRequest(request: Request) {
      requests.push({ path: new URL(request.url).pathname, body: JSON.parse(request.data || "{}") });
      const reply = replies.shift();
      if (reply === "stall") return;
      if (reply) request.onload(reply);
      else request.onerror(new Error("reply lost"));
    },
  });
  return {
    window, requests, opened, menus, toast: toast.promise,
    expirePing() {
      if (!pingDeadline) throw new Error("Expected a script-owned ping deadline");
      pingDeadline();
    },
  };
}

const receipt = (status: number, body: object): Reply => ({ status, responseText: JSON.stringify(body) });

test.each([
  ["lost reply", undefined],
  ["unsigned 503", receipt(503, { success: false })],
  ["uncertain server reply", receipt(500, { success: false, message: "download admission uncertain" })],
  ["timeout response", receipt(408, { success: false })],
  ["malformed success", { status: 200, responseText: "<html>login</html>" }],
  ["redirect target's refusal", { ...receipt(403, { success: false }), finalUrl: "http://127.0.0.1:17800/other" }],
] as const)("userscript does not reopen the download on %s", async (_name, reply) => {
  const app = loadUserscript([reply, receipt(200, {})]);
  app.window.open(target);

  expect(await app.toast).toContain("may have received");
  expect(app.opened).toEqual([]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download", "/ping"]);
});

test("a failed liveness probe bypasses a later click without replaying the unconfirmed one", async () => {
  const app = loadUserscript([undefined, undefined]);
  app.window.open(target);

  expect(await app.toast).toContain("may have received");
  expect(app.opened).toEqual([]);

  const next = "https://example.test/next.zip";
  app.window.open(next);
  expect(app.opened).toEqual([next]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download", "/ping"]);
});

test("a successful liveness probe allows a later click to be handed off", async () => {
  const app = loadUserscript([undefined, receipt(200, {}), receipt(200, { success: true })]);
  app.window.open(target);
  expect(await app.toast).toContain("may have received");

  app.window.open("https://example.test/next.zip");
  expect(app.opened).toEqual([]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download", "/ping", "/download"]);
});

test("a manager that ignores the ping timeout cannot keep later probes stuck", async () => {
  const app = loadUserscript([undefined, "stall", receipt(200, {}), receipt(200, { success: true })]);
  app.window.open(target);
  expect(await app.toast).toContain("may have received");

  const testConnection = [...app.menus].find(([name]) => name.includes("Test connection"))?.[1];
  if (!testConnection) throw new Error("Expected the connection-test menu command");
  const coalesced = testConnection();
  app.expirePing();
  await coalesced;
  expect(app.opened).toEqual([]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download", "/ping"]);

  await testConnection();
  app.window.open("https://example.test/next.zip");
  expect(app.opened).toEqual([]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download", "/ping", "/ping", "/download"]);
});

test("userscript reopens the browser after the server proves the confirmation queue was full", async () => {
  const app = loadUserscript([receipt(503, { success: false, code: "queue_full" })]);
  app.window.open(target);

  expect(await app.toast).toContain("handed back to the browser");
  expect(app.opened).toEqual([target]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download"]);
});

test("userscript stops after an uncertain batch without replaying the confirmed or possibly admitted links", async () => {
  const links = Array.from({ length: 110 }, (_, i) => `https://example.test/${i}.zip`);
  const app = loadUserscript([receipt(200, { success: true }), receipt(503, { success: false }), receipt(200, {})], links);
  const batch = [...app.menus].find(([name]) => name.includes("Download all links"));
  if (!batch) throw new Error("Expected the download-all menu command");
  await batch[1]();

  expect(await app.toast).toContain("50/110 confirmed; the last batch may have been received");
  expect(app.requests).toEqual([
    { path: "/download/batch", body: { urls: links.slice(0, 50), referrer: "https://example.test/", cookies: "" } },
    { path: "/download/batch", body: { urls: links.slice(50, 100), referrer: "https://example.test/", cookies: "" } },
    { path: "/ping", body: {} },
  ]);
  expect(app.opened).toEqual([]);
});
