// 按外壳的拼法包起产物，放进一个假网页里执行。

import { beforeAll, describe, expect, test } from "bun:test";
import { createContext, runInContext } from "node:vm";
import { buildPageScript, buildSniffer } from "../build-sniffer";
import { linkReplies, takeFromWorker, type WorkerPage } from "./page-fetch";
import type { ScriptMeta } from "./page-script";

let sniffer = "";
let runtime = "";
beforeAll(async () => {
  [sniffer, runtime] = await Promise.all([buildSniffer(), buildPageScript()]);
});

/** 让响应体与已排队的回调跑完，不等真实时间。 */
const settle = async () => {
  for (let turn = 0; turn < 10; turn++) await new Promise((resolve) => setImmediate(resolve));
};

/** 能挂事件监听、能收发的最小网页环境。 */
function fakePage(href: string, extra: Record<string, unknown> = {}) {
  const document = Object.assign(new EventTarget(), {
    readyState: "loading",
    referrer: "",
    documentElement: null,
    visibilityState: "visible",
    querySelectorAll: () => [],
  });
  const window = new EventTarget();
  /** 网页里的定时器由测试推进。 */
  const timers: { run: () => void; at: number }[] = [];
  const sandbox: Record<string, unknown> = {
    document,
    location: new URL(href),
    navigator: { language: "en" },
    addEventListener: window.addEventListener.bind(window),
    removeEventListener: window.removeEventListener.bind(window),
    URL,
    URLSearchParams,
    CustomEvent,
    Event,
    TextEncoder,
    TextDecoder,
    Blob,
    Response,
    ReadableStream,
    ReadableStreamDefaultReader,
    setTimeout: (run: () => void, ms = 0) => timers.push({ run, at: ms }),
    clearTimeout: () => {},
    history: { pushState() {}, replaceState() {} },
    console,
    ...extra,
  };
  sandbox.window = sandbox;
  sandbox.self = sandbox;
  sandbox.globalThis = sandbox;
  sandbox.top ??= sandbox;
  createContext(sandbox);
  const elapse = () => {
    for (const timer of timers.splice(0).sort((a, b) => a.at - b.at)) timer.run();
  };
  return { sandbox, document, window, elapse };
}

describe("嗅探脚本产物", () => {
  async function run(config: string, extra: Record<string, unknown> = {}) {
    const posted: string[] = [];
    let listener: (event: { data: string }) => void = () => {};
    class Element {
      attributes: Record<string, string> = {};
      getAttribute(name: string) {
        return this.attributes[name] ?? null;
      }
      setAttribute() {}
    }
    class HTMLAnchorElement extends Element {
      click() {}
      dispatchEvent() {
        return true;
      }
    }
    const page = fakePage("https://v.example.com/watch", {
      Element,
      HTMLAnchorElement,
      HTMLMediaElement: class extends Element {},
      HTMLVideoElement: class extends Element {},
      XMLHttpRequest: class extends EventTarget {
        open() {}
        send() {}
        setRequestHeader() {}
      },
      fetch: async () => new Response("", { headers: { "content-type": "video/mp4", "content-length": "1234" } }),
      fluxdownPage: {
        postMessage: (text: string) => posted.push(text),
        addEventListener: (_type: string, added: (event: { data: string }) => void) => (listener = added),
      },
      ...extra,
    });
    runInContext(`((fluxdownConfig)=>{${sniffer}\n})(${config})`, page.sandbox);
    /** 点一个链接。 */
    const click = (href: string, attributes: Record<string, string>) => {
      const event = new Event("click");
      const link = Object.assign(new HTMLAnchorElement(), { href, attributes });
      event.composedPath = () => [link as unknown as EventTarget];
      page.window.dispatchEvent(event);
    };
    /** 钩子交来的上报。 */
    const hook = (detail: unknown) =>
      page.document.dispatchEvent(new CustomEvent("__fluxdown_report", { detail: JSON.stringify(detail) }));
    const reports = () => posted.filter((text) => text.startsWith("{")).map((text) => JSON.parse(text));
    return { page, posted, click, hook, reports, ask: (command: unknown) => listener({ data: JSON.stringify(command) }) };
  }

  test("没有配置时能执行：报到、上报网页的请求、答链接", async () => {
    const { page, posted, ask } = await run("null");
    expect(posted).toContain('file:{"t":"ready"}');
    await runInContext('fetch("https://cdn.test/a.mp4")', page.sandbox);
    await settle();
    expect(posted.map((text) => (text.startsWith("{") ? JSON.parse(text) : null))).toContainEqual({
      t: "resource",
      url: "https://cdn.test/a.mp4",
      mime: "video/mp4",
      size: 1234,
    });
    ask({ t: "links", id: 3 });
    await settle();
    expect(posted.at(-1)).toBe('links:{"id":3,"links":[],"done":true}');
  });

  test("带 download 属性的链接没写名字也上报", async () => {
    const { click, reports } = await run("null");
    click("https://v.example.com/get?id=1", { download: "" });
    click("https://v.example.com/page", {});
    expect(reports()).toEqual([{ t: "name", url: "https://v.example.com/get?id=1", name: "" }]);
  });

  test("清单里没选中的编码不再单独上报", async () => {
    const { hook, reports } = await run("null");
    const at = (name: string) => `https://cdn.test/c7/c7-${name}.m4s`;
    const video = (name: string, codecs: string, bandwidth: number) => ({ url: at(name), height: 1080, codecs, bandwidth });
    hook({
      t: "manifest",
      manifestUrl: "https://v.example.com/api/playurl",
      manifest: { video: [video("avc", "avc1.64", 900), video("hev", "hev1.1", 600)], audio: [{ url: at("a"), bandwidth: 192 }] },
    });
    for (const name of ["hev", "a"]) hook({ t: "resource", url: `${at(name)}?sig=2`, mime: "video/mp4", via: "fetch" });
    hook({ t: "resource", url: "https://cdn.test/c8/other.mp4", mime: "video/mp4", via: "fetch" });
    expect(reports().map((message) => message.t)).toEqual(["tracks", "resource"]);
    expect(reports()[0]).not.toHaveProperty("members");
    expect(reports()[1].url).toBe("https://cdn.test/c8/other.mp4");
  });

  test("register() 一返回就上报 Service Worker 作用域，不用等刷新", async () => {
    class ServiceWorkerContainer {
      controller = null;
      async register(_url: string) {
        return { scope: "https://v.example.com/" };
      }
      async getRegistration() {
        return undefined;
      }
    }
    const container = new ServiceWorkerContainer();
    // 钩子按 `instanceof Promise` 认返回值：假网页要和这里用同一个 Promise。
    const { reports } = await run("null", { Promise, ServiceWorkerContainer, navigator: { language: "en", serviceWorker: container } });
    expect(reports()).toEqual([]);
    await container.register("/sw.js");
    await settle();
    expect(reports()).toEqual([{ t: "sw", scope: "https://v.example.com/" }]);
  });

  test("Service Worker 拼的下载先答 pending 再收正文；判断不了答 unknown", async () => {
    let finish = () => {};
    const body = new ReadableStream({
      start(controller) {
        finish = () => {
          controller.enqueue(new TextEncoder().encode("abc"));
          controller.close();
        };
      },
    });
    let scope: string | undefined = "https://v.example.com/";
    // Chromium 里 Worker 拼的同源响应也是 `basic`。
    const response = new Response(body, { headers: { "content-type": "application/zip" } });
    Object.defineProperty(response, "type", { value: "basic" });
    let fetched = 0;
    const serviceWorker = { controller: {} as object | null, getRegistration: async () => scope && { scope } };
    const { posted, ask } = await run("null", {
      AbortController,
      fetch: async () => (++fetched === 1 ? response : new Response("gone", { status: 410 })),
      navigator: { language: "en", serviceWorker },
    });
    const take = (id: number) => ask({ t: "take", id, url: "https://v.example.com/f.zip", form: false });
    take(1);
    await settle();
    expect(posted.at(-1)).toBe('file:{"t":"pending","id":1}');
    finish();
    await settle();
    expect(JSON.parse(posted.at(-1)!.slice("file:".length))).toMatchObject({ t: "found", id: 1, size: 3 });
    // 只能取一次的内容再要就没有了。
    take(2);
    await settle();
    expect(posted.at(-1)).toBe('file:{"t":"missing","id":2}');
    scope = undefined;
    take(3);
    await settle();
    expect(posted.at(-1)).toBe('file:{"t":"missing","id":3,"unknown":true}');
    // 没有被接管的页面请求会走网络，一次都不能发。
    scope = "https://v.example.com/";
    serviceWorker.controller = null;
    take(4);
    await settle();
    expect(posted.at(-1)).toBe('file:{"t":"missing","id":4,"unknown":true}');
    expect(fetched).toBe(2);
  });

  test("带配置与坏配置也能执行", async () => {
    for (const config of ['{"packs":[],"revocations":null,"communityEnabled":true,"floatButton":false}', '{"packs":7}', "[]"]) {
      expect((await run(config)).posted).toContain('file:{"t":"ready"}');
    }
  });
});

const META: ScriptMeta = {
  identity: "a@x",
  scriptId: "s",
  version: "1.0.0",
  world: "isolated",
  matches: ["https://*.example.com/*"],
  excludeMatches: [],
  runAt: "document_start",
  allFrames: false,
};

function inject(source: string, meta: Partial<ScriptMeta> = {}, extra: Record<string, unknown> = {}, world?: Record<string, unknown>) {
  const sent: { c: number; m: Record<string, unknown> }[] = [];
  const errors: unknown[][] = [];
  const listeners: ((event: { data: string }) => void)[] = [];
  const page = fakePage("https://www.example.com/p", {
    console: { error: (...args: unknown[]) => errors.push(args) },
    log: [] as unknown[],
    fluxdownScripts: {
      postMessage: (text: string) => sent.push(JSON.parse(text)),
      addEventListener: (_type: string, listener: (event: { data: string }) => void) => listeners.push(listener),
    },
    ...extra,
    ...world,
  });
  runInContext(`((fluxdownMeta,fluxdownRun)=>{${runtime}\n})(${JSON.stringify({ ...META, ...meta })},function(fluxdown){${source}\n})`, page.sandbox);
  const answer = (c: number, r: unknown) => listeners.forEach((listener) => listener({ data: JSON.stringify({ c, r }) }));
  return { ...page, sent, errors, answer, log: page.sandbox.log as unknown[] };
}

describe("插件页面脚本运行时", () => {
  test("隔离环境里 fluxdown 经消息对象往返", async () => {
    const page = inject('fluxdown.invoke("f",{n:1}).then(v=>log.push(v),e=>log.push(e.message));log.push(globalThis.fluxdown===fluxdown,this===globalThis)');
    expect(page.log).toEqual([true, true]);
    expect(page.sent[0].m).toMatchObject({ v: 1, op: "invoke", name: "f", args: { n: 1 } });
    page.answer(page.sent[0].c + 1, { ok: true, value: "别人的" });
    page.answer(page.sent[0].c, { ok: true, value: "好" });
    await settle();
    expect(page.log.at(-1)).toBe("好");
  });

  test("超长消息不发出去，直接报错", async () => {
    const page = inject('fluxdown.storage.set("k","x".repeat(300000)).catch(e=>log.push(e.message))');
    await settle();
    expect([page.sent.length, page.log]).toEqual([0, ["message too large"]]);
  });

  test("网页环境没有 fluxdown", () => {
    const page = inject("log.push(typeof fluxdown, typeof globalThis.fluxdown)", { world: "main" });
    expect(page.log).toEqual(["undefined", "undefined"]);
  });

  test("地址不符、被排除或在内嵌框架里不运行", () => {
    const source = "log.push(1)";
    expect(inject(source, { matches: ["https://other.test/*"] }).log).toEqual([]);
    expect(inject(source, { excludeMatches: ["https://www.example.com/p"] }).log).toEqual([]);
    expect(inject(source, {}, { top: {} }).log).toEqual([]);
    expect(inject(source, { allFrames: true }, { top: {} }).log).toEqual([1]);
  });

  test("runAt：等到时机，只运行一次", async () => {
    const end = inject("log.push(1)", { runAt: "document_end" });
    const idle = inject("log.push(1)", { runAt: "document_idle" });
    expect([end.log, idle.log]).toEqual([[], []]);
    for (const page of [end, idle]) page.document.dispatchEvent(new Event("DOMContentLoaded"));
    expect([end.log, idle.log]).toEqual([[1], []]);
    idle.window.dispatchEvent(new Event("load"));
    idle.elapse();
    expect(idle.log).toEqual([1]);
  });

  test("document_idle 不被迟迟不来的 load 拖住", () => {
    const page = inject("log.push(1)", { runAt: "document_idle" });
    page.document.dispatchEvent(new Event("DOMContentLoaded"));
    page.elapse();
    expect(page.log).toEqual([1]);
  });

  test("脚本抛错只写控制台", () => {
    const page = inject('throw new Error("坏了")');
    expect(String(page.errors[0][0])).toContain("a@x/s");
  });
});

describe("本页链接与 Service Worker 下载", () => {
  test("链接分条不超限，最后一条 done，单条超限的丢掉", () => {
    const links = [{ url: "x".repeat(300_000) }, ...Array.from({ length: 5 }, (_, n) => ({ url: `${n}${"y".repeat(100_000)}` }))];
    const replies = linkReplies(1, links);
    expect(replies.every((text) => text.length <= 256 * 1024)).toBe(true);
    const parsed = replies.map((text) => JSON.parse(text.slice("links:".length)));
    expect(parsed.map((reply) => reply.done)).toEqual([false, false, true]);
    expect(parsed.flatMap((reply) => reply.links)).toEqual(links.slice(1));
  });

  const worker = (response: Response, patch: Partial<WorkerPage> = {}): WorkerPage => ({
    href: "https://a.test/k/index.html",
    scope: async () => "https://a.test/k/",
    fetch: (async () => response) as unknown as typeof fetch,
    after: () => () => {},
    ...patch,
  });
  const file = () =>
    new Response("abc", { headers: { "content-type": "application/octet-stream", "content-disposition": "attachment; filename*=UTF-8''%E7%89%87.mp4" } });

  test("作用域内取到内容与名字", async () => {
    const found = await takeFromWorker(worker(file()), "https://a.test/k/stream/1");
    expect(found && "blob" in found && [found.name, await found.blob.text()]).toEqual(["片.mp4", "abc"]);
  });

  test("网页不当内容收，正文不等", async () => {
    let cancelled = false;
    const endless = new ReadableStream({ cancel: () => void (cancelled = true) });
    const page = new Response(endless, { headers: { "content-type": "text/html" } });
    let pending = 0;
    expect(await takeFromWorker(worker(page), "https://a.test/k/f.zip", () => void pending++)).toBeNull();
    expect([cancelled, pending]).toEqual([true, 0]);
  });

  test("10 秒没有响应头就中止，算取不到", async () => {
    let expire = () => {};
    let waited = 0;
    let settled = 0;
    const hanging = worker(file(), {
      fetch: ((_url: string, init: RequestInit) => {
        const { promise, reject } = Promise.withResolvers<Response>();
        init.signal?.addEventListener("abort", () => reject(new Error("aborted")));
        return promise;
      }) as unknown as typeof fetch,
      after: (run, ms) => {
        [expire, waited] = [run, ms];
        return () => void settled++;
      },
    });
    const taking = takeFromWorker(hanging, "https://a.test/k/1");
    await settle();
    expire();
    expect([await taking, waited, settled]).toEqual([null, 10_000, 1]);
    const failing = worker(file(), { fetch: (async () => Promise.reject(new TypeError("x"))) as unknown as typeof fetch });
    expect(await takeFromWorker(failing, "https://a.test/k/1")).toBeNull();
  });

  test("跨源、没有被接管是判断不了；网页或错误答复是取不到", async () => {
    const url = "https://a.test/k/stream/1";
    const unknown = { unknown: true };
    expect(await takeFromWorker(worker(file()), "https://b.test/k/1")).toEqual(unknown);
    expect(await takeFromWorker(worker(file(), { scope: async () => undefined }), url)).toEqual(unknown);
    expect(await takeFromWorker(worker(file(), { scope: async () => "https://a.test/other/" }), url)).toEqual(unknown);
    expect(await takeFromWorker(worker(file(), { scope: () => Promise.reject(new Error("sandbox")) }), url)).toEqual(unknown);
    expect(await takeFromWorker(worker(new Response("<p>", { headers: { "content-type": "text/html; charset=utf-8" } })), url)).toBeNull();
    expect(await takeFromWorker(worker(new Response("", { status: 404 })), url)).toBeNull();
  });
});
