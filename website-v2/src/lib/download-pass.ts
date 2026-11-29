/**
 * 官网浏览器下载的通行证 Cookie，`/api/download` 据此给浏览器 dl-cn 镜像（download-gate.ts::needsDownloadPass），
 * 应用内更新不需要。两种：
 *
 * - 验证码通行证 `fd_dl_pass`：浏览器先过 ESA AI 验证码（规则 `download-pass`，见 download-captcha.ts），
 *   再由 `POST /api/download/pass` 签发。
 * - 会员通行证 `fd_dl_member`：账户中心 BFF `POST /api/account/download-pass` 向 FluxCloud 核验套餐能力
 *   `downloadUnlimited` 后签发；免验证码，且下载不受镜像配额与预算限制（download-member.ts）。
 *
 * 值为 `<到期 Unix 秒>.<HMAC-SHA256(secret, 用途 + 到期 + 访客 IP) base64url>`：无状态、绑定访客 IP，
 * 脚本拿到一次也不能把 Cookie 分发到别的出口使用；两种通行证的签名输入按用途区分，不能互换。
 * 密钥为 `DOWNLOAD_PASS_SECRET`。
 */
import { createHmac, timingSafeEqual } from "node:crypto";

export const DOWNLOAD_PASS_COOKIE = "fd_dl_pass";
/** 通行证有效时长：覆盖一次下载页停留里连点几个文件与断点重试。 */
export const DOWNLOAD_PASS_TTL_SEC = 30 * 60;
export const MEMBER_PASS_COOKIE = "fd_dl_member";
/** 会员通行证有效时长：打开下载页时续签；会员到期 / 退出登录后最多再沿用这么久。 */
export const MEMBER_PASS_TTL_SEC = 12 * 3600;

const TOKEN = /^(\d{1,12})\.([A-Za-z0-9_-]{43})$/;

/** 签名输入的用途前缀：验证码通行证沿用无前缀的旧格式，已签发的 Cookie 继续有效。 */
type Scope = "" | "member\n";

function sign(secret: string, scope: Scope, expires: number, ip: string): string {
  return createHmac("sha256", secret).update(`${scope}${expires}\n${ip}`).digest("base64url");
}

function issue(secret: string, scope: Scope, ttlSec: number, ip: string, now: number): string {
  const expires = Math.floor(now / 1000) + ttlSec;
  return `${expires}.${sign(secret, scope, expires, ip)}`;
}

function verify(secret: string, scope: Scope, token: string | null, ip: string, now: number): boolean {
  const match = token ? TOKEN.exec(token) : null;
  if (!match) return false;
  const expires = Number(match[1]);
  if (expires * 1000 <= now) return false;
  const expected = Buffer.from(sign(secret, scope, expires, ip));
  const actual = Buffer.from(match[2]);
  return actual.length === expected.length && timingSafeEqual(actual, expected);
}

function readCookie(request: Request, name: string): string | null {
  for (const part of request.headers.get("cookie")?.split(";") ?? []) {
    const eq = part.indexOf("=");
    if (eq > 0 && part.slice(0, eq).trim() === name) return part.slice(eq + 1).trim();
  }
  return null;
}

/** 给访客 IP 签发验证码通行证。 */
export function issueDownloadPass(secret: string, ip: string, now = Date.now()): string {
  return issue(secret, "", DOWNLOAD_PASS_TTL_SEC, ip, now);
}

/** 验证码通行证未过期、签名正确且签发给同一访客 IP。 */
export function verifyDownloadPass(secret: string, token: string | null, ip: string, now = Date.now()): boolean {
  return verify(secret, "", token, ip, now);
}

/** 请求 Cookie 里的验证码通行证（没有返回 null）。 */
export function readDownloadPass(request: Request): string | null {
  return readCookie(request, DOWNLOAD_PASS_COOKIE);
}

/** 给已核验会员的访客 IP 签发会员通行证。 */
export function issueMemberPass(secret: string, ip: string, now = Date.now()): string {
  return issue(secret, "member\n", MEMBER_PASS_TTL_SEC, ip, now);
}

/** 请求带着签发给同一访客 IP、未过期的会员通行证。 */
export function hasMemberPass(secret: string, request: Request, ip: string, now = Date.now()): boolean {
  return verify(secret, "member\n", readCookie(request, MEMBER_PASS_COOKIE), ip, now);
}

/**
 * 请求是否经 ESA 回源（fluxdown.com）：反代按 `X-Fluxdown-Edge-Key` 鉴别结果写 `X-Fluxdown-Edge`
 * 并覆盖访客自带的同名头。只有经 ESA 的请求才过了边缘验签；旧域名（Cloudflare）与直连源站都不是。
 */
export function viaEdge(request: Request): boolean {
  return request.headers.get("x-fluxdown-edge") === "1";
}
