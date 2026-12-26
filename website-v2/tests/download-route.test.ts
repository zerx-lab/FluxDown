import { afterAll, beforeEach, expect, mock, test } from "bun:test";
import { bustApiCaches } from "../src/lib/api-cache";
import { markReleaseViewer, recordUpdateAssets, resetReleaseViewers } from "../src/lib/download-gate";
import { DOWNLOAD_PASS_COOKIE, MEMBER_PASS_COOKIE, issueDownloadPass, issueMemberPass } from "../src/lib/download-pass";

let configured = true;
let cdnConfigured = true;
const MAINLAND_IP = "114.114.114.114";
const MAINLAND_IPV6 = "2408:8207:78ae:7a51:f55e:4f2f:261d:ccc9";
/** 反代按边缘国家码（ESA Ali-Ip-Country / CF-IPCountry）写入的 X-Client-Country。 */
const COUNTRY: Record<string, string> = {
  [MAINLAND_IP]: "CN", [MAINLAND_IPV6]: "CN", "114.114.114.115": "CN", "114.114.115.1": "CN",
  "8.8.8.8": "US", "1.1.1.1": "HK",
};
const signatures: string[] = [];
const PASS_SECRET = "pass-secret";
let budgetGb = 0;
let cnbEnabled = false;
// 与 bt-guard-proxy.test.ts / download-pass.test.ts 共用同一进程的模块表：bun 的 mock.module 首次注册后导出名集合即固定，此处必须含全部 astro:env/server 导出。
const envMock = () => ({
  GITHUB_TOKEN: "", GITHUB_REPO: "owner/repo", FLUXCLOUD_API_BASE: "http://cloud.test", DOWNLOAD_PASS_SECRET: PASS_SECRET,
  CN_CDN_DAILY_BUDGET_GB: budgetGb, CNB_DOWNLOAD_ENABLED: cnbEnabled,
});
/** FluxCloud `GET /api/v1/me` 认得的访问令牌 → 是否有套餐能力 downloadUnlimited。 */
const CLOUD_TOKENS: Record<string, boolean> = { "member-access-token-01": true, "free-access-token-0001": false };
mock.module("astro:env/server", envMock);
const { resetMemberCache } = await import("../src/lib/download-member");
const ossMock = () => ({
  ossConfigured: configured,
  cdnConfigured,
  cdnDownloadUrl: (key: string, network: string) => {
    signatures.push("CDN");
    return `https://cdn.example/${key}?auth_key=${network}`;
  },
  releaseObjectKey: (tag: string, name: string) => `${tag}/${name}`,
  presignOssHeadUrl: (key: string) => {
    signatures.push("HEAD");
    return `https://oss.example/${key}`;
  },
});
mock.module("../src/lib/oss", ossMock);
let pan123Configured = false;
let pan123Link: string | null = "https://pan.example/app.zip";
const pan123Mock = () => ({
  pan123Configured,
  pan123DownloadUrl: async (key: string, size: number) => {
    signatures.push(`PAN123 ${key} ${size}`);
    return pan123Link;
  },
});
mock.module("../src/lib/pan123", pan123Mock);
const { GET } = await import("../src/pages/api/download/[filename]");
const originalFetch = globalThis.fetch;
let draft = false;
let prerelease = false;
let status = 200;
let headSize = "12";
/** CNB HEAD 的响应：状态码 + content-length；null = 网络错误。 */
let cnbHead: { status: number; size: string } | null = { status: 200, size: "12" };
let requests: string[] = [];
let sequence = 0;
/** 各来源返回的校验和正文；`null` = 连不上。`digest` 始终按 `sums()` 计算。 */
const sums = () => `${"a".repeat(64)}  app-${sequence}.zip\n`;
let cnbSums: string | null = null;
let githubSums: string | null = null;
let hasDigest = true;
const sha256 = (text: string) => new Bun.CryptoHasher("sha256").update(text).digest("hex");

/** 把当前 `v${sequence}/app.zip` 登记为更新清单资产（/api/release 生成清单时登记）：更新器只能经镜像拿它。 */
function manifest() {
  recordUpdateAssets("stable", [{ tag: `v${sequence}`, name: "app.zip" }]);
}

beforeEach(() => {
  bustApiCaches();
  resetMemberCache();
  resetReleaseViewers();
  markReleaseViewer(MAINLAND_IP);
  configured = true;
  cdnConfigured = true;
  mock.module("../src/lib/oss", ossMock);
  budgetGb = 0;
  cnbEnabled = false;
  cnbHead = { status: 200, size: "12" };
  mock.module("astro:env/server", envMock);
  pan123Configured = false;
  pan123Link = "https://pan.example/app.zip";
  mock.module("../src/lib/pan123", pan123Mock);
  prerelease = false;
  status = 200;
  headSize = "12";
  signatures.length = 0;
  requests = [];
  sequence++;
  cnbSums = null;
  githubSums = null;
  hasDigest = true;
  manifest();
  globalThis.fetch = (async (input, init) => {
    const url = String(input);
    requests.push(url);
    if (url.endsWith("/SHA256SUMS-app.txt") && init?.method !== "HEAD") {
      const text = url.startsWith("https://cnb.cool/") ? cnbSums : githubSums;
      if (text === null) throw new Error("unreachable");
      return new Response(text);
    }
    if (url === "http://cloud.test/api/v1/me") {
      const token = new Headers(init?.headers).get("authorization")?.replace(/^Bearer /, "") ?? "";
      if (!(token in CLOUD_TOKENS)) return Response.json({ code: "unauthorized" }, { status: 401 });
      return Response.json({ plan: "pro", entitlements: { downloadUnlimited: CLOUD_TOKENS[token] } });
    }
    if (url.startsWith("https://cnb.cool/")) {
      if (!cnbHead) throw new Error("cnb unreachable");
      return new Response(null, { status: cnbHead.status, headers: { "content-length": cnbHead.size } });
    }
    if (init?.method === "HEAD") return new Response(null, { headers: { "content-length": headSize } });
    if (status !== 200) return new Response(null, { status });
    const release = { tag_name: `v${sequence}`, draft, prerelease, assets: [{
      name: "app.zip", size: 12,
      browser_download_url: `https://github.com/owner/repo/releases/download/v${sequence}/app.zip`,
    }, {
      name: "SHA256SUMS-app.txt", size: 12,
      browser_download_url: `https://github.com/owner/repo/releases/download/v${sequence}/SHA256SUMS-app.txt`,
      digest: hasDigest ? `sha256:${sha256(sums())}` : null,
    }] };
    return Response.json(url.includes("/tags/") ? release : [release]);
  }) as typeof fetch;
});
afterAll(() => { globalThis.fetch = originalFetch; mock.restore(); });

/** 签发给 `ip` 的验证码通行证 Cookie（浏览器经 POST /api/download/pass 换取）。 */
function pass(ip = MAINLAND_IP, now = Date.now()): string {
  return `${DOWNLOAD_PASS_COOKIE}=${issueDownloadPass(PASS_SECRET, ip, now)}`;
}

/** 缺省模拟读过发布清单的大陆访客；clientIp 传空串时不带 X-Client-IP（按 TCP 对端 10.0.0.1）。 */
async function get(
  source = "", tag = `v${sequence}`, filename = "app.zip", clientIp = MAINLAND_IP, userAgent = "", cookie = "",
  token = "",
) {
  const url = new URL(`https://site.example/api/download/${filename}`);
  if (source) url.searchParams.set("source", source);
  if (tag) url.searchParams.set("tag", tag);
  const headers: Record<string, string> = {};
  if (clientIp) headers["x-client-ip"] = clientIp;
  if (COUNTRY[clientIp]) headers["x-client-country"] = COUNTRY[clientIp];
  if (userAgent) headers["user-agent"] = userAgent;
  if (cookie) headers.cookie = cookie;
  if (token) headers.authorization = `Bearer ${token}`;
  const request = new Request(url, { headers });
  return GET({ params: { filename }, url, request, clientAddress: "10.0.0.1" } as Parameters<typeof GET>[0]);
}

test("mainland is the edge's country code over IPv4; IPv6, HK and unknown go to GitHub", async () => {
  // IPv6 签发的链接在只有 IPv4 的 dl-cn 上对不上网段（mirrorNetworkId），只能走 GitHub。
  for (const [ip, expected] of [[MAINLAND_IPV6, "github"], ["1.1.1.1", "github"], ["10.9.9.9", "github"]]) {
    markReleaseViewer(ip);
    const response = await get("auto", `v${sequence}`, "app.zip", ip, "Mozilla/5.0", pass(ip));
    expect(response.headers.get("X-Download-Source")).toBe(expected);
  }
  expect(signatures).toEqual([]);
});

test("github never signs or probes OSS, even for mainland visitors", async () => {
  const response = await get("github", `v${sequence}`, "app.zip", MAINLAND_IP);
  expect(response.status).toBe(302);
  expect(response.headers.get("X-Download-Source")).toBe("github");
  expect(signatures).toEqual([]);
  expect(requests.length).toBe(1);
});

test("visitors outside mainland China go straight to GitHub without probing", async () => {
  for (const source of ["auto", "", "unknown"]) {
    const response = await get(source, `v${sequence}`, "app.zip", "8.8.8.8");
    expect(response.headers.get("X-Download-Source")).toBe("github");
  }
  // 无 X-Client-IP 时按 TCP 对端判定，同样不是大陆。
  expect((await get("auto", `v${sequence}`, "app.zip", "")).headers.get("X-Download-Source")).toBe("github");
  expect(signatures).toEqual([]);
});

test("mainland visitors get a verified OSS asset through the signed CDN, else GitHub", async () => {
  for (const source of ["auto", ""]) {
    const response = await get(source, `v${sequence}`, "app.zip", MAINLAND_IP);
    expect(response.headers.get("X-Download-Source")).toBe("cdn");
    // 链接绑定访客 /24：114.114.114.x → 727272。
    expect(response.headers.get("Location")).toBe(`https://cdn.example/v${sequence}/app.zip?auth_key=727272`);
  }
  // HEAD 结果缓存：同一资产只探测一次。
  expect(signatures).toEqual(["HEAD", "CDN", "CDN"]);
  sequence++;
  manifest();
  headSize = "11";
  signatures.length = 0;
  const missing = await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP);
  expect(missing.headers.get("X-Download-Source")).toBe("github");
  expect(signatures).toEqual(["HEAD"]);
});

test("CDN routing is off until both the CDN key and OSS credentials are configured", async () => {
  for (const [cdn, oss] of [[false, true], [true, false]]) {
    cdnConfigured = cdn;
    configured = oss;
    mock.module("../src/lib/oss", ossMock);
    bustApiCaches();
    expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP)).headers.get("X-Download-Source")).toBe("github");
    expect((await get("oss")).status).toBe(503);
  }
  expect(signatures).toEqual([]);
});

test("forced OSS outside mainland China goes to GitHub instead of the paid CDN", async () => {
  const response = await get("oss", `v${sequence}`, "app.zip", "8.8.8.8");
  expect(response.headers.get("X-Download-Source")).toBe("github");
  expect(signatures).toEqual([]);
});

test("mainland requests that never read the release manifest or come from scripts go to GitHub", async () => {
  resetReleaseViewers();
  for (const source of ["auto", "", "oss"]) {
    expect((await get(source)).headers.get("X-Download-Source")).toBe("github");
  }
  markReleaseViewer(MAINLAND_IP);
  manifest();
  for (const ua of ["curl/8.7.1", "python-requests/2.32", "Go-http-client/2.0", "Wget/1.21"]) {
    expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, ua)).headers.get("X-Download-Source")).toBe("github");
  }
  expect(signatures).toEqual([]);
  // 应用内更新（含不带 User-Agent 的旧客户端）与带验证码通行证的浏览器照常走 CDN。
  for (const ua of ["fluxdown-agent/0.5.9", "fluxdown-android/0.5.9", ""]) {
    expect((await get("", `v${sequence}`, "app.zip", MAINLAND_IP, ua)).headers.get("X-Download-Source")).toBe("cdn");
  }
  expect((await get("", `v${sequence}`, "app.zip", MAINLAND_IP, "Mozilla/5.0 (Windows NT 10.0)", pass()))
    .headers.get("X-Download-Source")).toBe("cdn");
});

test("browsers need a captcha pass bound to their IP for the mirror; updaters never do", async () => {
  const browser = "Mozilla/5.0 (Windows NT 10.0)";
  const tampered = pass().replace(/.$/, (c) => (c === "A" ? "B" : "A"));
  for (const cookie of ["", pass("8.8.8.8"), tampered, `${DOWNLOAD_PASS_COOKIE}=`, `other=${pass().split("=")[1]}`]) {
    expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, browser, cookie)).headers.get("X-Download-Source"))
      .toBe("github");
  }
  // 不认识的非更新器 User-Agent 同样要通行证。
  expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, "SomeDownloader/1.0")).headers.get("X-Download-Source"))
    .toBe("github");
  expect(signatures).toEqual([]);
  expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, browser, `a=1; ${pass()}`))
    .headers.get("X-Download-Source")).toBe("cdn");
  // 通行证过期后回落 GitHub。
  const expired = pass(MAINLAND_IP, Date.now() - 30 * 60 * 1000);
  expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, browser, expired)).headers.get("X-Download-Source"))
    .toBe("github");
  // 自升级不带 Cookie 也照常拿镜像。
  for (const ua of ["fluxdown-agent/0.6.0", "fluxdown-android/1.2.3", ""]) {
    expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, ua)).headers.get("X-Download-Source")).toBe("cdn");
  }
});

test("reading the manifest admits the visitor for 24 hours", async () => {
  const originalNow = Date.now;
  let now = originalNow();
  Date.now = () => now;
  try {
    resetReleaseViewers();
    markReleaseViewer(MAINLAND_IP, now);
    manifest();
    now += 24 * 3600 * 1000 - 1;
    expect((await get("auto")).headers.get("X-Download-Source")).toBe("cdn");
    now += 2;
    bustApiCaches();
    expect((await get("auto")).headers.get("X-Download-Source")).toBe("github");
  } finally {
    Date.now = originalNow;
  }
});

test("size mismatch: mainland falls back to GitHub, forced OSS returns 503 without Location", async () => {
  headSize = "11";
  expect((await get("")).headers.get("X-Download-Source")).toBe("github");
  const response = await get("oss");
  expect(response.status).toBe(503);
  expect(response.headers.has("Location")).toBe(false);
  expect(signatures).toEqual(["HEAD"]);
});

test("updaters only get current-manifest assets from the mirror; browsers with a pass can fetch any", async () => {
  recordUpdateAssets("stable", [{ tag: `v${sequence + 100}`, name: "app.zip" }]);
  for (const ua of ["", "fluxdown-agent/0.6.6", "fluxdown-android/0.6.6"]) {
    for (const source of ["auto", "oss"]) {
      const response = await get(source, `v${sequence}`, "app.zip", MAINLAND_IP, ua);
      // 成本闸挡回的不是「镜像不可用」：source=oss 也走 GitHub，不返回 503。
      expect(response.headers.get("X-Download-Source")).toBe("github");
      expect(response.headers.get("X-Download-Limit")).toBe("asset");
    }
  }
  expect(signatures).toEqual([]);
  const browser = await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, "Mozilla/5.0 (Windows NT 10.0)", pass());
  expect(browser.headers.get("X-Download-Source")).toBe("cdn");
  expect(browser.headers.has("X-Download-Limit")).toBe(false);
});

test("re-signing the same file per IP is capped, then GitHub with X-Download-Limit", async () => {
  for (let i = 0; i < 8; i++) {
    expect((await get("auto")).headers.get("X-Download-Source")).toBe("cdn");
  }
  const capped = await get("auto");
  expect(capped.headers.get("X-Download-Source")).toBe("github");
  expect(capped.headers.get("X-Download-Limit")).toBe("ip-quota");
  // 配额按访客 IP 计：同网段的另一台机器不受影响。
  markReleaseViewer("114.114.114.115");
  expect((await get("auto", `v${sequence}`, "app.zip", "114.114.114.115")).headers.get("X-Download-Source")).toBe("cdn");
});

test("daily budget: updaters stop at 80% so browsers keep the remainder", async () => {
  // 资产 12 字节：预算 14 字节时更新器上限 11.2 字节，浏览器 14 字节。
  budgetGb = 14e-9;
  mock.module("astro:env/server", envMock);
  const updater = await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, "fluxdown-agent/0.6.6");
  expect(updater.headers.get("X-Download-Source")).toBe("github");
  expect(updater.headers.get("X-Download-Limit")).toBe("budget");
  expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, "Mozilla/5.0", pass())).headers.get("X-Download-Source"))
    .toBe("cdn");
  // 预算用掉 12 字节后，另一 IP 的新签发超出预算。
  markReleaseViewer("114.114.115.1");
  const other = await get("auto", `v${sequence}`, "app.zip", "114.114.115.1", "Mozilla/5.0", pass("114.114.115.1"));
  expect(other.headers.get("X-Download-Limit")).toBe("budget");
});

test("members skip the mirror cost gate without consuming it; FluxCloud is asked once per token", async () => {
  // 资产 12 字节：预算 14 字节时更新器上限 11.2 字节，浏览器 14 字节。
  budgetGb = 14e-9;
  mock.module("astro:env/server", envMock);
  const updater = "fluxdown-agent/0.6.6";
  for (let i = 0; i < 10; i++) {
    const response = await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, updater, "", "member-access-token-01");
    expect(response.headers.get("X-Download-Source")).toBe("cdn");
    expect(response.headers.get("X-Download-Member")).toBe("1");
  }
  expect(requests.filter((url) => url.startsWith("http://cloud.test/")).length).toBe(1);
  // 非会员与无效令牌照旧受预算限制。
  for (const token of ["free-access-token-0001", "revoked-access-token-1"]) {
    const response = await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, updater, "", token);
    expect(response.headers.get("X-Download-Limit")).toBe("budget");
    expect(response.headers.has("X-Download-Member")).toBe(false);
  }
  // 会员的签发没有计入当日预算与每 IP 配额：浏览器仍拿得到镜像。
  expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, "Mozilla/5.0", pass())).headers.get("X-Download-Source"))
    .toBe("cdn");
});

test("a member pass replaces the captcha pass and lifts the per-IP quota for browsers", async () => {
  const browser = "Mozilla/5.0 (Windows NT 10.0)";
  const member = `${MEMBER_PASS_COOKIE}=${issueMemberPass(PASS_SECRET, MAINLAND_IP)}`;
  for (let i = 0; i < 10; i++) {
    const response = await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, browser, member);
    expect(response.headers.get("X-Download-Source")).toBe("cdn");
    expect(response.headers.get("X-Download-Member")).toBe("1");
  }
  // 绑定签发 IP；验证码通行证的值换到会员 Cookie 名下不算。
  for (const cookie of [
    `${MEMBER_PASS_COOKIE}=${issueMemberPass(PASS_SECRET, "114.114.114.115")}`,
    `${MEMBER_PASS_COOKIE}=${issueDownloadPass(PASS_SECRET, MAINLAND_IP)}`,
  ]) {
    expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, browser, cookie)).headers.get("X-Download-Source"))
      .toBe("github");
  }
});

/** 开启 123，并把当前 `v${sequence}/app.zip` 登记为更新清单资产（/api/release 生成清单时登记）。 */
function enablePan123(link: string | null = "https://pan.example/app.zip") {
  pan123Configured = true;
  pan123Link = link;
  mock.module("../src/lib/pan123", pan123Mock);
  recordUpdateAssets("stable", [{ tag: `v${sequence}`, name: "app.zip" }]);
}

test("mainland: only >=0.6.0 updaters get 123pan; browsers and UA-less old updaters keep dl-cn", async () => {
  enablePan123();
  for (const [ua, cookie] of [["Mozilla/5.0 (Windows NT 10.0)", pass()], ["", ""]]) {
    expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, ua, cookie)).headers.get("X-Download-Source"))
      .toBe("cdn");
  }
  expect(signatures).toEqual(["HEAD", "CDN", "CDN"]);
  signatures.length = 0;
  const response = await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, "fluxdown-agent/0.6.0");
  expect(response.headers.get("X-Download-Source")).toBe("pan123");
  expect(response.headers.get("Location")).toBe("https://pan.example/app.zip");
  // 123 不可用（缺资产 / 大小不符 / 超时）时大陆更新器回落 dl-cn 镜像，镜像也不行才是 GitHub。
  enablePan123(null);
  expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, "fluxdown-agent/0.6.0")).headers.get("X-Download-Source"))
    .toBe("cdn");
  expect(signatures).toEqual([`PAN123 v${sequence}/app.zip 12`, `PAN123 v${sequence}/app.zip 12`, "CDN"]);
  headSize = "11";
  sequence++;
  enablePan123(null);
  expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, "fluxdown-agent/0.6.0")).headers.get("X-Download-Source"))
    .toBe("github");
  expect((await get("oss", `v${sequence}`, "app.zip", MAINLAND_IP, "fluxdown-agent/0.6.0")).status).toBe(503);
});

test("outside mainland: 123pan needs a strict >=0.6.0 updater User-Agent", async () => {
  enablePan123();
  markReleaseViewer("8.8.8.8");
  for (const ua of ["fluxdown-agent/0.6.0", "fluxdown-android/0.6.0", "fluxdown-agent/0.6.0-rc.1", "fluxdown-android/1.0.0"]) {
    expect((await get("", `v${sequence}`, "app.zip", "8.8.8.8", ua)).headers.get("X-Download-Source")).toBe("pan123");
  }
  signatures.length = 0;
  for (const ua of [
    "", "Mozilla/5.0", "fluxdown-agent/0.5.9", "fluxdown-cli/0.6.0", "fluxdown-test/0.6.0",
    "fluxdown-agent/0.6", "fluxdown-agent/0.6.0 Mozilla/5.0", "Mozilla/5.0 fluxdown-agent/0.6.0",
  ]) {
    expect((await get("", `v${sequence}`, "app.zip", "8.8.8.8", ua)).headers.get("X-Download-Source")).toBe("github");
  }
  expect(signatures).toEqual([]);
  // 123 不可用时非大陆更新器直接 GitHub，不消耗付费镜像；source=oss 也不返回 503。
  enablePan123(null);
  expect((await get("oss", `v${sequence}`, "app.zip", "8.8.8.8", "fluxdown-agent/0.6.0")).headers.get("X-Download-Source"))
    .toBe("github");
  expect(signatures).toEqual([`PAN123 v${sequence}/app.zip 12`]);
});

test("123pan only signs assets in the current update manifest, within the per-IP quota", async () => {
  enablePan123();
  markReleaseViewer("8.8.8.8");
  const updater = "fluxdown-agent/0.6.0";
  // 历史版本 / 非更新组件不在清单：不签 123。
  expect((await get("", `v${sequence}`, "other.zip", "8.8.8.8", updater)).status).toBe(404);
  recordUpdateAssets("stable", [{ tag: `v${sequence + 100}`, name: "app.zip" }]);
  expect((await get("", `v${sequence}`, "app.zip", "8.8.8.8", updater)).headers.get("X-Download-Source")).toBe("github");
  expect(signatures).toEqual([]);
  // 另一渠道的清单同样有效。
  recordUpdateAssets("frontier", [{ tag: `v${sequence}`, name: "app.zip" }]);
  for (let i = 0; i < 10; i++) {
    expect((await get("", `v${sequence}`, "app.zip", "8.8.8.8", updater)).headers.get("X-Download-Source")).toBe("pan123");
  }
  // 同一 IP 24 小时内签满 10 条后回落：非大陆 GitHub，大陆 dl-cn。
  expect((await get("", `v${sequence}`, "app.zip", "8.8.8.8", updater)).headers.get("X-Download-Source")).toBe("github");
  expect((await get("", `v${sequence}`, "app.zip", MAINLAND_IP, updater)).headers.get("X-Download-Source")).toBe("pan123");
  expect(signatures.filter((s) => s.startsWith("PAN123")).length).toBe(11);
});

const getSums = (source = "") =>
  get(source, `v${sequence}`, "SHA256SUMS-app.txt", MAINLAND_IP, "fluxdown-agent/0.6.14");

test("checksums are served by the site from CNB on every request, even when GitHub is unreachable", async () => {
  enableCnb();
  cnbSums = sums();
  // 更新器检查一次、下载前再查一次：重复请求不能被换到 GitHub。
  for (let i = 0; i < 3; i++) {
    const response = await getSums();
    expect(response.status).toBe(200);
    expect(await response.text()).toBe(sums());
  }
  expect(requests.filter((url) => url.endsWith("/SHA256SUMS-app.txt")).length).toBe(1);
});

test("checksums that differ from the GitHub digest are never served", async () => {
  enableCnb();
  cnbSums = `${"b".repeat(64)}  app.zip\n`;
  githubSums = sums();
  expect(await (await getSums()).text()).toBe(sums());

  sequence++;
  githubSums = null;
  expect((await getSums()).headers.get("X-Download-Source")).toBe("github");

  sequence++;
  cnbSums = sums();
  hasDigest = false;
  expect((await getSums()).status).toBe(302);
});

test("checksums skip CNB when it is disabled and redirect for source=github", async () => {
  cnbSums = sums();
  githubSums = sums();
  expect((await getSums("github")).status).toBe(302);
  expect((await getSums()).status).toBe(200);
  expect(requests.some((url) => url.startsWith("https://cnb.cool/"))).toBe(false);
});

function enableCnb() {
  cnbEnabled = true;
  mock.module("astro:env/server", envMock);
}

test("mainland visitors get CNB first, without captcha, manifest visit or IPv4", async () => {
  enableCnb();
  enablePan123();
  resetReleaseViewers();
  for (const [ip, ua] of [
    [MAINLAND_IP, "Mozilla/5.0"], [MAINLAND_IPV6, "Mozilla/5.0"],
    ["114.114.114.115", "fluxdown-agent/0.6.14"], ["114.114.115.1", ""],
  ]) {
    const response = await get("auto", `v${sequence}`, "app.zip", ip, ua);
    expect(response.headers.get("X-Download-Source")).toBe("cnb");
    expect(response.headers.get("Location"))
      .toBe(`https://cnb.cool/zerx-lab/FluxDown/-/releases/download/v${sequence}/app.zip`);
  }
  expect(signatures).toEqual([]);
});

test("CNB is skipped outside mainland, for scripts, source=github and checksum files", async () => {
  enableCnb();
  markReleaseViewer("8.8.8.8");
  const tag = `v${sequence}`;
  for (const response of [
    await get("auto", tag, "app.zip", "8.8.8.8", "fluxdown-agent/0.6.14"),
    await get("auto", tag, "app.zip", MAINLAND_IP, "curl/8.7.1"),
    await get("github", tag, "app.zip", MAINLAND_IP, "Mozilla/5.0"),
  ]) {
    expect(response.headers.get("X-Download-Source")).toBe("github");
  }
  expect(requests.some((url) => url.startsWith("https://cnb.cool/"))).toBe(false);
});

test("CNB missing, wrong size or unreachable falls back to dl-cn, then GitHub", async () => {
  enableCnb();
  for (const head of [{ status: 404, size: "12" }, { status: 200, size: "11" }, null]) {
    sequence++;
    manifest();
    cnbHead = head;
    headSize = "12";
    expect((await get("auto")).headers.get("X-Download-Source")).toBe("cdn");
    sequence++;
    manifest();
    headSize = "11";
    expect((await get("auto")).headers.get("X-Download-Source")).toBe("github");
  }
});

test("a repeated request for the same file means CNB failed: updaters move on at once, browsers after three", async () => {
  enableCnb();
  const originalNow = Date.now;
  let now = originalNow();
  Date.now = () => now;
  try {
    const updater = () => get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, "fluxdown-agent/0.6.14");
    expect((await updater()).headers.get("X-Download-Source")).toBe("cnb");
    expect((await updater()).headers.get("X-Download-Source")).toBe("cdn");
    // 只影响这个 IP；窗口过后重新优先 CNB。
    const browser = () => get("auto", `v${sequence}`, "app.zip", "114.114.114.115", "Mozilla/5.0");
    for (let i = 0; i < 3; i++) expect((await browser()).headers.get("X-Download-Source")).toBe("cnb");
    expect((await browser()).headers.get("X-Download-Source")).toBe("github");
    now += 30 * 60_000;
    expect((await updater()).headers.get("X-Download-Source")).toBe("cnb");
  } finally {
    Date.now = originalNow;
  }
});

test("123pan obeys the download gate, source=github and stale metadata", async () => {
  const originalNow = Date.now;
  let now = originalNow();
  // 下载元数据缓存在首个请求时创建并捕获 Date.now：必须先替换。
  Date.now = () => now;
  try {
    resetReleaseViewers();
    enablePan123();
    const updater = "fluxdown-agent/0.6.0";
    expect((await get("", `v${sequence}`, "app.zip", "8.8.8.8", updater)).headers.get("X-Download-Source")).toBe("github");
    expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, updater)).headers.get("X-Download-Source")).toBe("github");
    markReleaseViewer(MAINLAND_IP, now);
    expect((await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, "curl/8.7.1")).headers.get("X-Download-Source"))
      .toBe("github");
    expect((await get("github", `v${sequence}`, "app.zip", MAINLAND_IP, updater)).headers.get("X-Download-Source"))
      .toBe("github");
    expect(signatures).toEqual([]);
    now += 120_001;
    status = 503;
    const fallback = await get("auto", `v${sequence}`, "app.zip", MAINLAND_IP, updater);
    expect(fallback.headers.get("X-Download-Source")).toBe("github");
    expect(fallback.headers.get("X-Download-Metadata")).toBe("stale");
    expect(signatures).toEqual([]);
  } finally {
    Date.now = originalNow;
  }
});

test("unconfigured OSS is explicit 503", async () => {
  configured = false;
  mock.module("../src/lib/oss", ossMock);
  expect((await get("oss")).status).toBe(503);
  expect(signatures).toEqual([]);
});

test("draft and missing assets never sign; explicit previews remain supported", async () => {
  draft = true;
  expect((await get("oss")).status).toBe(403);
  expect(signatures).toEqual([]);
  bustApiCaches();
  draft = false;
  prerelease = true;
  expect((await get("github")).status).toBe(302);
  expect((await get("oss", `v${sequence}`, "unknown.zip")).status).toBe(404);
  expect((await get("github", "")).status).toBe(404);
  expect(signatures).toEqual([]);
});

test("stale metadata only redirects to GitHub; webhook invalidation removes fallback", async () => {
  const originalNow = Date.now;
  let now = originalNow();
  Date.now = () => now;
  try {
    expect((await get("github")).status).toBe(302);
    now += 120_001;
    cdnConfigured = true;
    status = 503;
    const fallback = await get();
    expect(fallback.status).toBe(302);
    expect(fallback.headers.get("X-Download-Source")).toBe("github");
    expect(fallback.headers.get("X-Download-Metadata")).toBe("stale");
    expect((await get("auto")).headers.get("X-Download-Source")).toBe("github");
    expect((await get("oss")).status).toBe(503);
    expect(signatures).toEqual([]);
    bustApiCaches();
    expect((await get("github")).status).toBe(503);
  } finally {
    Date.now = originalNow;
  }
});

for (const failure of [
  new DOMException("body timed out", "TimeoutError"),
  new DOMException("body aborted", "AbortError"),
  new TypeError("terminated"),
]) {
  test(`response body ${failure.name} preserves stale GitHub fallback without OSS signing`, async () => {
    const originalNow = Date.now;
    let now = originalNow();
    Date.now = () => now;
    try {
      expect((await get("github")).status).toBe(302);
      now += 120_001;
      globalThis.fetch = (async () => new Response(new ReadableStream({
        start(controller) { controller.error(failure); },
      }))) as typeof fetch;
      const fallback = await get();
      expect(fallback.status).toBe(302);
      expect(fallback.headers.get("X-Download-Source")).toBe("github");
      expect(fallback.headers.get("X-Download-Metadata")).toBe("stale");
      expect((await get("oss")).status).toBe(503);
      expect(signatures).toEqual([]);
      globalThis.fetch = (async () => { throw new TypeError("network down"); }) as typeof fetch;
      expect((await get("github")).status).toBe(302);
      now += 480_000;
      expect((await get("github")).status).toBe(503);
    } finally {
      Date.now = originalNow;
    }
  });
}

for (const body of ["{broken JSON", JSON.stringify({ tag_name: "invalid" })]) {
  test(`complete invalid response does not use stale metadata: ${body}`, async () => {
    const originalNow = Date.now;
    let now = originalNow();
    Date.now = () => now;
    try {
      expect((await get("github")).status).toBe(302);
      now += 120_001;
      globalThis.fetch = (async () => new Response(body)) as typeof fetch;
      expect((await get("github")).status).toBe(500);
      globalThis.fetch = (async () => { throw new TypeError("network down"); }) as typeof fetch;
      expect((await get("github")).status).toBe(503);
      expect(signatures).toEqual([]);
    } finally {
      Date.now = originalNow;
    }
  });
}

test("canonical repository casing works for tag and latest without changing tag or filename casing", async () => {
  const tag = `V${sequence}`;
  const filename = "App.ZIP";
  const location = `https://github.com/Owner/Repo/releases/download/${tag}/${filename}`;
  globalThis.fetch = (async (input) => {
    const release = { tag_name: tag, draft: false, prerelease: false, assets: [{
      name: filename, size: 12, browser_download_url: location,
    }] };
    return Response.json(String(input).includes("/tags/") ? release : [release]);
  }) as typeof fetch;
  for (const requestedTag of [tag, ""]) {
    const response = await get("github", requestedTag, filename);
    expect(response.status).toBe(302);
    expect(response.headers.get("Location")).toBe(location);
  }
  expect((await get("github", tag, "app.zip")).status).toBe(404);
  expect((await get("github", tag.toLowerCase(), filename)).status).toBe(500);
  expect(signatures).toEqual([]);
});

test("404 remains authoritative and cold API outages cannot produce signatures", async () => {
  status = 404;
  expect((await get("oss")).status).toBe(404);
  bustApiCaches();
  status = 503;
  expect((await get("github")).status).toBe(503);
  expect((await get("oss")).status).toBe(503);
  expect(signatures).toEqual([]);
});

const HIT_URL = "http://cloud.test/api/v1/site/traffic/hit";
const BROWSER = "Mozilla/5.0 (Windows NT 10.0) Chrome/120";

test("browser downloads with a valid fd_src report a download hit without blocking the 302", async () => {
  const response = await get("github", `v${sequence}`, "app.zip", "8.8.8.8", BROWSER, "a=1; fd_src=partner-a");
  expect(response.status).toBe(302);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(requests.filter((url) => url === HIT_URL).length).toBe(1);
});

test("traffic attribution skips updaters, scripts, invalid slugs and failed downloads", async () => {
  const hits = () => requests.filter((url) => url === HIT_URL).length;
  await get("github", `v${sequence}`, "app.zip", "8.8.8.8", "fluxdown-agent/0.6.6", "fd_src=partner-a");
  await get("github", `v${sequence}`, "app.zip", "8.8.8.8", "", "fd_src=partner-a");
  await get("github", `v${sequence}`, "app.zip", "8.8.8.8", "curl/8.0", "fd_src=partner-a");
  await get("github", `v${sequence}`, "app.zip", "8.8.8.8", BROWSER, "fd_src=Bad_Slug");
  await get("github", `v${sequence}`, "app.zip", "8.8.8.8", BROWSER, "");
  expect((await get("github", `v${sequence}`, "missing.zip", "8.8.8.8", BROWSER, "fd_src=partner-a")).status).toBe(404);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(hits()).toBe(0);
});
