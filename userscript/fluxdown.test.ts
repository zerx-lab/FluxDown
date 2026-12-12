import { expect, test } from "bun:test";
import { setImmediate } from "node:timers/promises";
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
  const notifications: string[] = [];
  const stalled = Promise.withResolvers<Request>();
  const deadlines = new Map<number, { callback: () => void; delay: number }>();
  let nextTimer = 0;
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
      const id = ++nextTimer;
      deadlines.set(id, { callback, delay });
      return id;
    },
    clearTimeout(id: number) { deadlines.delete(id); },
    GM_getValue: (key: string, fallback: unknown) => settings.get(key) ?? fallback,
    GM_setValue: (key: string, value: unknown) => settings.set(key, value),
    GM_registerMenuCommand: (name: string, run: () => Promise<void>) => menus.set(name, run),
    GM_notification: ({ text }: { text: string }) => {
      notifications.push(text);
      toast.resolve(text);
    },
    GM_xmlhttpRequest(request: Request) {
      requests.push({ path: new URL(request.url).pathname, body: JSON.parse(request.data || "{}") });
      const reply = replies.shift();
      if (reply === "stall") stalled.resolve(request);
      else if (reply) request.onload(reply);
      else request.onerror(new Error("reply lost"));
    },
  });
  return {
    window, requests, opened, notifications, toast: toast.promise, stalled: stalled.promise,
    expireDeadline(delay: number) {
      const entry = [...deadlines].find(([, timer]) => timer.delay === delay);
      if (!entry) throw new Error(`Expected a script-owned ${delay}ms deadline`);
      const [id, { callback }] = entry;
      deadlines.delete(id);
      callback();
    },
    runMenu(caption: string) {
      const run = [...menus].find(([name]) => name.includes(caption))?.[1];
      if (!run) throw new Error(`Expected the ${caption} menu command`);
      return run();
    },
  };
}

const receipt = (status: number, body: object): Reply => ({ status, responseText: JSON.stringify(body) });

test.each([
  ["lost reply", undefined],
  ["unmarked 403", receipt(403, { success: false })],
  ["unmarked 503", receipt(503, { success: false })],
  ["queue code on 403", receipt(403, { success: false, code: "queue_full" })],
  ["not-admitted code on 403", receipt(403, { success: false, code: "capture_not_admitted" })],
  ["capture refusal code on 503", receipt(503, { success: false, code: "capture_rejected" })],
  ["refusal code without explicit failure", receipt(403, { code: "capture_rejected" })],
  ["uncertain server reply", receipt(500, { success: false, message: "download admission uncertain" })],
  ["timeout response", receipt(408, { success: false })],
  ["malformed success", { status: 200, responseText: "<html>login</html>" }],
  ["redirect target's refusal", { ...receipt(403, { success: false, code: "capture_rejected" }), finalUrl: "http://127.0.0.1:17800/other" }],
] as const)("userscript does not reopen the download on %s", async (_name, reply) => {
  const app = loadUserscript([reply, receipt(200, {})]);
  app.window.open(target);

  expect(await app.toast).toContain("may have received");
  expect(app.opened).toEqual([]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download", "/ping"]);
});

test("userscript bounds a stalled POST and ignores a late refusal", async () => {
  const app = loadUserscript(["stall", receipt(200, {})]);
  app.window.open(target);

  const request = await app.stalled;
  app.expireDeadline(35000);
  const message = await app.toast;
  expect(message).toContain("may have received");

  request.onload(receipt(403, { success: false, code: "capture_rejected" }));
  await setImmediate();

  expect(app.notifications).toEqual([message]);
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

  const coalesced = app.runMenu("Test connection");
  app.expireDeadline(1500);
  await coalesced;
  expect(app.opened).toEqual([]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download", "/ping"]);

  await app.runMenu("Test connection");
  app.window.open("https://example.test/next.zip");
  expect(app.opened).toEqual([]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download", "/ping", "/ping", "/download"]);
});

test.each([
  [400, "capture_rejected", "returned status 400"],
  [401, "capture_rejected", "missing or wrong token"],
  [403, "capture_rejected", "missing or wrong token"],
  [404, "capture_rejected", "capture is turned off"],
  [503, "queue_full", "confirmation queue is full"],
  [503, "capture_not_admitted", "returned status 503"],
] as const)("userscript reopens the browser on proven refusal %i (%s)", async (status, code, reason) => {
  const app = loadUserscript([receipt(status, { success: false, code })]);
  app.window.open(target);

  const message = await app.toast;
  expect(message).toContain(reason);
  expect(message).toContain("handed back to the browser");
  expect(app.opened).toEqual([target]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download"]);
});

const links = Array.from({ length: 110 }, (_, i) => `https://example.test/${i}.zip`);
const accepted = receipt(200, { success: true });

test.each([
  [{ failedCount: 1 }, "delivery failed"],
  [{ uncertainCount: 1 }, "delivery is uncertain"],
  [{ transactionIds: ["waiting"] }, "Confirm the download"],
] as const)("admission does not imply delivery: %j", async (data, message) => {
  const app = loadUserscript([receipt(200, { success: true, data })]);
  app.window.open(target);
  expect(await app.toast).toContain(message);
  expect(app.opened).toEqual([]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download"]);
});

test("accepted chunks report partial delivery without replaying any URL", async () => {
  const app = loadUserscript([
    receipt(200, { success: true, data: { failedCount: 2, uncertainCount: 1 } }),
    receipt(200, { success: true, data: { failedCount: 1, pendingCount: 3 } }),
    accepted,
  ], links);
  await app.runMenu("Download all links");
  expect(await app.toast).toContain("accepted 110/110: 3 failed, 1 uncertain, 3 pending confirmation");
  expect(app.requests.flatMap(({ body }) => body.urls)).toEqual(links);
  expect(app.opened).toEqual([]);
});

test("a completely failed admission result never replays the batch", async () => {
  const batch = links.slice(0, 3);
  const app = loadUserscript([receipt(200, { success: true, data: { failedCount: 3 } })], batch);
  await app.runMenu("Download all links");
  expect(await app.toast).toContain("accepted 3/3: 3 failed");
  expect(app.requests.map(({ body }) => body.urls)).toEqual([batch]);
  expect(app.opened).toEqual([]);
});

test.each([403, 503])("userscript stops a batch with an unmarked %i response", async (status) => {
  const app = loadUserscript([accepted, receipt(status, { success: false }), receipt(200, {})], links);
  await app.runMenu("Download all links");

  expect(await app.toast).toContain("50/110 confirmed; the last batch may have been received");
  expect(app.requests).toEqual([
    { path: "/download/batch", body: { urls: links.slice(0, 50), referrer: "https://example.test/", cookies: "" } },
    { path: "/download/batch", body: { urls: links.slice(50, 100), referrer: "https://example.test/", cookies: "" } },
    { path: "/ping", body: {} },
  ]);
  expect(app.opened).toEqual([]);
});

test.each([
  [403, "capture_rejected", "Sending interrupted; sent 50/110"],
  [503, "queue_full", "confirmation queue is full; 50/110 confirmed"],
] as const)("userscript stops a batch on proven refusal %i (%s)", async (status, code, message) => {
  const app = loadUserscript([accepted, receipt(status, { success: false, code })], links);
  await app.runMenu("Download all links");

  expect(await app.toast).toContain(message);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download/batch", "/download/batch"]);
  expect(app.opened).toEqual([]);
});

test("userscript stops a batch on a POST deadline and ignores late acceptance", async () => {
  const app = loadUserscript([accepted, "stall", receipt(200, {})], links);
  const done = app.runMenu("Download all links");

  const request = await app.stalled;
  app.expireDeadline(35000);
  await done;
  const message = await app.toast;
  expect(message).toContain("50/110 confirmed; the last batch may have been received");

  request.onload(accepted);
  await setImmediate();

  expect(app.notifications).toEqual([message]);
  expect(app.requests.map(({ path }) => path)).toEqual(["/download/batch", "/download/batch", "/ping"]);
  expect(app.opened).toEqual([]);
});
