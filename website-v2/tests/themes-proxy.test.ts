import { afterAll, beforeEach, expect, mock, test } from "bun:test";

let base = "http://cloud.test";
const configure = () => mock.module("astro:env/server", () => ({
  GITHUB_TOKEN: "", GITHUB_REPO: "owner/repo", FLUXCLOUD_API_BASE: base, DOWNLOAD_PASS_SECRET: undefined,
  CN_CDN_DAILY_BUDGET_GB: 0,
  FLUXCLOUD_SITE_STATS_TOKEN: undefined,
}));
configure();
// 动态 import：路由模块须在 astro:env/server 被 mock 之后才加载。
const { GET } = await import("../src/pages/api/themes/[...path]");
const originalFetch = globalThis.fetch;

interface Seen { url: string; headers: Record<string, string> }
let seen: Seen[] = [];
let reply: () => Response = () => Response.json({});

beforeEach(() => {
  base = "http://cloud.test";
  configure();
  seen = [];
  reply = () => Response.json({});
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    seen.push({ url: String(input), headers: Object.fromEntries(new Headers(init?.headers).entries()) });
    return reply();
  }) as typeof fetch;
});
afterAll(() => { globalThis.fetch = originalFetch; mock.restore(); });

const get = (path: string, headers: Record<string, string> = {}) =>
  GET({
    params: { path: path.split("?")[0] },
    request: new Request(`https://site.example/api/themes/${path}`, { headers: { "x-client-ip": "203.0.113.7", ...headers } }),
    clientAddress: "10.0.0.1",
  } as unknown as Parameters<typeof GET>[0]);

test("index.json 转发列表，透传 ETag 与访客 IP，缓存 60 秒", async () => {
  const body = JSON.stringify({ themes: [{ id: "k3x9" }] });
  reply = () => new Response(body, { headers: { "Content-Type": "application/json", ETag: '"abc"' } });
  const res = await get("index.json");
  expect(res.status).toBe(200);
  expect(await res.text()).toBe(body);
  expect(res.headers.get("etag")).toBe('"abc"');
  expect(res.headers.get("cache-control")).toBe("public, max-age=60");
  expect(seen[0].url).toBe("http://cloud.test/api/v1/themes");
  expect(seen[0].headers["x-forwarded-for"]).toBe("203.0.113.7");
});

test("index.json 带 If-None-Match 命中时回 304", async () => {
  reply = () => new Response(null, { status: 304, headers: { ETag: '"abc"' } });
  const res = await get("index.json", { "if-none-match": '"abc"' });
  expect(res.status).toBe(304);
  expect(res.headers.get("etag")).toBe('"abc"');
  expect(seen[0].headers["if-none-match"]).toBe('"abc"');
});

test("<id>.json 只回主题原文；rev 与当前修订一致才长缓存", async () => {
  const content = '{"format":"fluxdown.gpui-theme","schemaVersion":2}';
  reply = () => Response.json({ theme: { id: "k3x9", revision: 3 }, content });
  const res = await get("k3x9.json?rev=3");
  expect(res.status).toBe(200);
  expect(await res.text()).toBe(content);
  expect(res.headers.get("content-type")).toContain("application/json");
  expect(res.headers.get("cache-control")).toContain("max-age=86400");
  expect(seen[0].url).toBe("http://cloud.test/api/v1/themes/k3x9");

  for (const path of ["k3x9.json?rev=2", "k3x9.json"]) {
    expect((await get(path)).headers.get("cache-control")).toBe("public, max-age=300");
  }
});

test("上游 404 透传 theme_not_found；content 缺失为 502 upstream_invalid", async () => {
  reply = () => Response.json({ code: "theme_not_found" }, { status: 404 });
  const missing = await get("k3x9.json");
  expect(missing.status).toBe(404);
  expect(await missing.json()).toEqual({ code: "theme_not_found" });

  reply = () => Response.json({ theme: {} });
  const invalid = await get("k3x9.json");
  expect(invalid.status).toBe(502);
  expect(await invalid.json()).toEqual({ code: "upstream_invalid" });
});

test("非法路径 404 且不请求上游；未配置 base 为 502 not_configured", async () => {
  for (const path of ["themes/x/gpui.json", "../index.json", "K3X9.json", `${"a".repeat(33)}.json`, "k3x9.png", "k3x9"]) {
    expect((await get(path)).status).toBe(404);
  }
  expect(seen).toHaveLength(0);

  base = "";
  configure();
  const res = await get("index.json");
  expect(res.status).toBe(502);
  expect(await res.json()).toEqual({ code: "not_configured" });
});
