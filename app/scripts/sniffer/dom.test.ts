import { afterAll, beforeAll, expect, test } from "bun:test";
import { DomScanner } from "./dom";

interface Fake {
  tagName: string;
  nodeType: 1;
  shadowRoot: Fake | null;
  children: Fake[];
  querySelectorAll(selector: string): Fake[];
  [key: string]: unknown;
}

function el(tag: string, props: Record<string, unknown> = {}, children: Fake[] = []): Fake {
  const node: Fake = {
    tagName: tag.toUpperCase(),
    nodeType: 1,
    shadowRoot: null,
    ...props,
    children,
    querySelectorAll: () => node.children.flatMap((child) => [child, ...child.querySelectorAll("*")]),
  };
  return node;
}
const link = (href: string, download = "") => el("a", { href, download });

const timers: (() => void)[] = [];
let mutate: (records: unknown[]) => void = () => {};
const observed: unknown[] = [];
const globals = globalThis as Record<string, unknown>;
const before = { window: globals.window, MutationObserver: globals.MutationObserver };

beforeAll(() => {
  globals.window = { setTimeout: (run: () => void) => timers.push(run) };
  globals.MutationObserver = class {
    constructor(callback: (records: unknown[]) => void) {
      mutate = callback;
    }
    observe(node: unknown) {
      observed.push(node);
    }
  };
});
afterAll(() => Object.assign(globals, before));

function scanner(limit: number) {
  const reported: { t: string; url: string }[] = [];
  const scripts: unknown[] = [];
  const scan = new DomScanner({
    context: {
      classify: (url) => (/\.mp4$/.test(url) ? "video" : /\.png$/.test(url) ? "image" : /\.zip$/.test(url) ? "archive" : "other"),
      sniffImages: false,
      keyOf: () => undefined,
    },
    limit,
    ignored: (url) => url.includes("ads"),
    report: (message) => reported.push(message),
    script: (element) => scripts.push(element),
    changed: () => {},
  });
  return { scan, reported, scripts };
}

test("初次扫描连开放的 shadow root，去重，图片与普通网页链接不算", () => {
  const inner = el("#shadow", {}, [link("https://x.test/in.zip")]);
  const host = el("div");
  host.shadowRoot = inner;
  const root = el("html", {}, [
    el("video", { src: "https://x.test/play?id=1", currentSrc: "https://x.test/play?id=1", videoHeight: 0 }),
    link("https://x.test/a.zip"),
    link("https://x.test/a.zip"),
    link("https://x.test/p.png"),
    link("https://x.test/about"),
    link("magnet:?xt=urn:btih:1"),
    link("https://ads.test/a.zip"),
    host,
    el("script"),
  ]);
  const { scan, reported, scripts } = scanner(200);
  scan.start(root as unknown as Document);
  expect(reported.map((message) => [message.t, message.url])).toEqual([
    ["media", "https://x.test/play?id=1"],
    ["resource", "https://x.test/a.zip"],
    ["resource", "https://x.test/in.zip"],
  ]);
  expect(scripts).toHaveLength(1);
  expect(observed).toContain(inner);
});

test("改动节流处理，到上限为止，换页后重新计数", () => {
  const { scan, reported } = scanner(2);
  scan.start(el("html", {}, [link("https://x.test/1.zip")]) as unknown as Document);
  timers.length = 0;
  const added = el("div", {}, [link("https://x.test/2.zip"), link("https://x.test/3.zip")]);
  mutate([{ type: "childList", addedNodes: [added] }]);
  mutate([{ type: "childList", addedNodes: [link("https://x.test/4.zip")] }]);
  expect(timers).toHaveLength(1);
  expect(reported).toHaveLength(1);
  timers[0]();
  expect(reported.map((message) => message.url)).toEqual(["https://x.test/1.zip", "https://x.test/2.zip"]);
  scan.reset();
  timers.length = 0;
  mutate([{ type: "attributes", target: link("https://x.test/5.zip") }]);
  timers[0]();
  expect(reported.at(-1)?.url).toBe("https://x.test/5.zip");
});
