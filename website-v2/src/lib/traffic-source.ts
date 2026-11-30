/**
 * 合作链接来源统计（官网侧纯函数）：`/go/<slug>` 302 + 上报 FluxCloud，见 `src/pages/go/[slug].ts`。
 *
 * - 来源 Cookie `fd_src=<slug>`（30 天、最后一次来源覆盖、HttpOnly）：下载与注册时据此归因，
 *   只含合作站 slug，不含任何访客标识；FluxCloud 只存按日聚合计数与 2 天内删除的访客哈希。
 * - slug 与 targetPath 的规则与 FluxCloud 管理后台一致；官网对 FluxCloud 返回的 target 再校验一次，不合法回落 `/`。
 * - 上报请求本身见 `traffic-report.ts`（依赖 astro:env，与本文件分开以便单测）。
 */
import { isScriptUserAgent } from "./download-gate";

export const TRAFFIC_SOURCE_COOKIE = "fd_src";
export const TRAFFIC_SOURCE_MAX_AGE_SEC = 30 * 24 * 3600;

/** Cookie 属性：与契约一致（`Path=/; Max-Age=2592000; SameSite=Lax; Secure; HttpOnly`）。 */
export const TRAFFIC_SOURCE_COOKIE_OPTIONS = {
  path: "/",
  maxAge: TRAFFIC_SOURCE_MAX_AGE_SEC,
  sameSite: "lax",
  secure: true,
  httpOnly: true,
} as const;

/** 1–40 位小写字母 / 数字 / `-`，首尾非 `-`。 */
const SLUG_RE = /^[a-z0-9](?:[a-z0-9-]{0,38}[a-z0-9])?$/;

export function isTrafficSlug(value: unknown): value is string {
  return typeof value === "string" && SLUG_RE.test(value);
}

const TARGET_PATH_MAX = 200;
// 控制字符与空白（含 Unicode 空白）都拒绝：防头注入与 `/\t/evil.com` 之类的跨域形态。
const UNSAFE_TARGET_CHAR = /[\p{Cc}\p{Z}\\]/u;

/** 站内落地路径：以 `/` 开头、不以 `//` 开头、无 `\`、无控制字符 / 空白、≤ 200 字符；不合法返回 null。 */
export function safeTargetPath(value: unknown): string | null {
  if (typeof value !== "string" || value.length === 0 || value.length > TARGET_PATH_MAX) return null;
  if (!value.startsWith("/") || value.startsWith("//") || UNSAFE_TARGET_CHAR.test(value)) return null;
  return value;
}

/** 在脚本 / HTTP 库 UA（download-gate）之外，补上搜索引擎、链接预览与监控类爬虫；空 UA 一律按爬虫处理（真浏览器必带 UA）。 */
const CRAWLER_USER_AGENT =
  /\bbot|bot\b|slurp|facebookexternalhit|embedly|preview|whatsapp|lighthouse|pingdom|uptime|monitor|validator/i;

export function isCrawlerUserAgent(userAgent: string | null): boolean {
  if (!userAgent || userAgent.trim() === "") return true;
  return isScriptUserAgent(userAgent) || CRAWLER_USER_AGENT.test(userAgent);
}

/** 从 `Cookie` 请求头读合法的来源 slug；缺失 / 非法返回 null。 */
export function readTrafficSourceHeader(cookieHeader: string | null): string | null {
  if (!cookieHeader) return null;
  for (const part of cookieHeader.split(";")) {
    const eq = part.indexOf("=");
    if (eq < 0 || part.slice(0, eq).trim() !== TRAFFIC_SOURCE_COOKIE) continue;
    const value = part.slice(eq + 1).trim();
    return isTrafficSlug(value) ? value : null;
  }
  return null;
}

/** 注册 / 登录验证请求体的归因字段：Cookie 里有合法来源时 `{ trafficSource }`，否则空对象。 */
export function trafficSourceField(cookies: {
  get(name: string): { value: string } | undefined;
}): { trafficSource?: string } {
  const value = cookies.get(TRAFFIC_SOURCE_COOKIE)?.value;
  return isTrafficSlug(value) ? { trafficSource: value } : {};
}
