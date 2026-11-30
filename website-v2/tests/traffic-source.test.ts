import { afterAll, beforeEach, describe, expect, mock, test } from "bun:test";
import {
  TRAFFIC_SOURCE_COOKIE,
  isCrawlerUserAgent,
  isTrafficSlug,
  readTrafficSourceHeader,
  safeTargetPath,
  trafficSourceField,
} from "../src/lib/traffic-source";

describe("isTrafficSlug", () => {
  test("接受 1–40 位小写字母数字与中间连字符", () => {
    for (const slug of ["a", "7", "partner-a", "a-b-c", "a".repeat(40), "0day"]) expect(isTrafficSlug(slug)).toBe(true);
  });
  test("拒绝大写、首尾连字符、超长、特殊字符与非字符串", () => {
    for (const slug of ["", "-a", "a-", "A", "partner_a", "a b", "a/b", "a.b", "中文", "a".repeat(41), "a\n"]) {
      expect(isTrafficSlug(slug)).toBe(false);
    }
    for (const value of [undefined, null, 1, {}, ["a"]]) expect(isTrafficSlug(value)).toBe(false);
  });
});

describe("safeTargetPath", () => {
  test("接受站内绝对路径（含查询串与片段）", () => {
    for (const path of ["/", "/download/", "/zh/pricing?ref=ABC#top", `/${"a".repeat(199)}`]) {
      expect(safeTargetPath(path)).toBe(path);
    }
  });
  test("拒绝跨域形态、反斜杠、控制字符、空白与超长", () => {
    const bad = [
      "", "download", "//evil.com", "/\\evil.com", "https://evil.com", "/a b", "/a\tb", "/a\nb", "/a\u0000b",
      "/a\u3000b", `/${"a".repeat(200)}`,
    ];
    for (const path of bad) expect(safeTargetPath(path)).toBeNull();
    for (const value of [undefined, null, 1, {}]) expect(safeTargetPath(value)).toBeNull();
  });
});

describe("isCrawlerUserAgent", () => {
  test("空 UA、搜索引擎、链接预览与脚本都按爬虫处理", () => {
    const crawlers = [
      null, "", "  ", "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
      "Mozilla/5.0 (compatible; bingbot/2.0)", "Mozilla/5.0 (compatible; Baiduspider/2.0)",
      "facebookexternalhit/1.1", "Slackbot-LinkExpanding 1.0", "WhatsApp/2.23", "curl/8.4.0", "python-requests/2.31",
      "Mozilla/5.0 (X11; Linux x86_64) HeadlessChrome/120", "Mozilla/5.0 Chrome-Lighthouse",
    ];
    for (const ua of crawlers) expect(isCrawlerUserAgent(ua)).toBe(true);
  });
  test("常见浏览器与 FluxDown 内置浏览器不算爬虫", () => {
    const browsers = [
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36",
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_1) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.1 Safari/605.1.15",
      "Mozilla/5.0 (iPhone; CPU iPhone OS 17_1 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148",
      "Mozilla/5.0 (Android 14; Mobile; rv:120.0) Gecko/120.0 Firefox/120.0",
    ];
    for (const ua of browsers) expect(isCrawlerUserAgent(ua)).toBe(false);
  });
});

describe("Cookie 解析", () => {
  test("从 Cookie 请求头读合法 slug，忽略同名前缀与非法值", () => {
    expect(readTrafficSourceHeader("fd_src=partner-a")).toBe("partner-a");
    expect(readTrafficSourceHeader("a=1; fd_src=partner-a; b=2")).toBe("partner-a");
    expect(readTrafficSourceHeader(" fd_src = x1 ")).toBe("x1");
    for (const header of [null, "", "a=1", "xfd_src=partner-a", "fd_src_x=partner-a", "fd_src=", "fd_src=Bad", "fd_src=-a", "fd_src=a b"]) {
      expect(readTrafficSourceHeader(header)).toBeNull();
    }
  });
  test("注册 / 登录归因字段：合法才带 trafficSource", () => {
    const jar = (value?: string) => ({
      get: (name: string) => (name === TRAFFIC_SOURCE_COOKIE && value !== undefined ? { value } : undefined),
    });
    expect(trafficSourceField(jar("partner-a"))).toEqual({ trafficSource: "partner-a" });
    expect(trafficSourceField(jar("Bad Slug"))).toEqual({});
    expect(trafficSourceField(jar())).toEqual({});
  });
});

// 与其余路由测试共用同一进程的模块表：mock.module 首次注册后导出名集合即固定，须含全部 astro:env/server 导出。
let token: string | undefined = "site-token";
const envMock = () => ({
  GITHUB_TOKEN: "", GITHUB_REPO: "owner/repo", FLUXCLOUD_API_BASE: "http://cloud.test/", DOWNLOAD_PASS_SECRET: undefined,
  CN_CDN_DAILY_BUDGET_GB: 0,
  FLUXCLOUD_SITE_STATS_TOKEN: token,
});
mock.module("astro:env/server", envMock);
const { reportTrafficHit } = await import("../src/lib/traffic-report");

describe("reportTrafficHit", () => {
  const originalFetch = globalThis.fetch;
  let calls: { url: string; init: RequestInit }[] = [];
  let reply: () => Response | Promise<Response> = () => Response.json({ target: "/pricing", tracked: true });

  beforeEach(() => {
    token = "site-token";
    mock.module("astro:env/server", envMock);
    calls = [];
    reply = () => Response.json({ target: "/pricing", tracked: true });
    globalThis.fetch = (async (input, init) => {
      calls.push({ url: String(input), init: init ?? {} });
      return reply();
    }) as typeof fetch;
  });
  afterAll(() => { globalThis.fetch = originalFetch; mock.restore(); });

  test("带 X-Site-Token 调 FluxCloud 并解析 { target, tracked }", async () => {
    expect(await reportTrafficHit("partner-a", "visit", "1.2.3.4", 1500)).toEqual({ target: "/pricing", tracked: true });
    expect(calls).toHaveLength(1);
    expect(calls[0].url).toBe("http://cloud.test/api/v1/site/traffic/hit");
    expect(calls[0].init.method).toBe("POST");
    expect(new Headers(calls[0].init.headers).get("x-site-token")).toBe("site-token");
    expect(JSON.parse(String(calls[0].init.body))).toEqual({ slug: "partner-a", kind: "visit", visitorIp: "1.2.3.4" });
  });

  test("未配置 token 或 slug 非法时不发请求", async () => {
    token = undefined;
    mock.module("astro:env/server", envMock);
    expect(await reportTrafficHit("partner-a", "visit", "1.2.3.4", 1500)).toBeNull();
    token = "site-token";
    mock.module("astro:env/server", envMock);
    expect(await reportTrafficHit("Bad", "visit", "1.2.3.4", 1500)).toBeNull();
    expect(calls).toHaveLength(0);
  });

  test("非 2xx、畸形体与网络错误都返回 null", async () => {
    reply = () => Response.json({ code: "traffic_source_not_found" }, { status: 404 });
    expect(await reportTrafficHit("partner-a", "download", "1.2.3.4", 1500)).toBeNull();
    reply = () => Response.json({ target: "/x" });
    expect(await reportTrafficHit("partner-a", "download", "1.2.3.4", 1500)).toBeNull();
    reply = () => Response.json([]);
    expect(await reportTrafficHit("partner-a", "download", "1.2.3.4", 1500)).toBeNull();
    reply = () => new Response("not json");
    expect(await reportTrafficHit("partner-a", "download", "1.2.3.4", 1500)).toBeNull();
    reply = () => { throw new Error("network down"); };
    expect(await reportTrafficHit("partner-a", "download", "1.2.3.4", 1500)).toBeNull();
  });
});
