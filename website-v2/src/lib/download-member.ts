/**
 * 会员下载豁免：FluxCloud 套餐能力 `downloadUnlimited` 为真的账号，官网下载与应用内更新不受下载镜像的
 * 成本闸限制——dl-cn 的每 IP 配额与全站每日预算、123 云盘的每 IP 签发配额都豁免，也不计入这些额度
 * （download-gate.ts）。下载准入本身（读过发布清单、非脚本 UA、更新器只拿当前清单资产）照旧。
 *
 * 两种凭据：
 * - 官网浏览器：会员通行证 Cookie（`hasMemberPass`，见 download-pass.ts），由账户中心 BFF
 *   `POST /api/account/download-pass` 核验后签发。
 * - 应用内更新：更新器带 `Authorization: Bearer <FluxCloud 访问令牌>`（客户端只在官方云端账号享有本能力时才带，
 *   见 native/agent/src/update/member.rs；跨域跳转时 HTTP 库会剥掉该头，不会发到 123 / OSS / GitHub）。
 *   这里经 FluxCloud `GET /api/v1/me` 核验，结果按令牌摘要缓存在进程内存（单容器部署）。
 */
import { createHash } from "node:crypto";
import { callUpstream } from "@/lib/cloud-proxy";
import { isRecord } from "@/lib/is-record";

/** FluxCloud 套餐能力键（server/crates/server/src/entitlement.rs::download_unlimited）。 */
export const DOWNLOAD_UNLIMITED = "downloadUnlimited";

/** 核验为会员的缓存时长：套餐变更最多这么久后生效（访问令牌本身 15 分钟过期）。 */
const MEMBER_TTL_MS = 10 * 60 * 1000;
/** 非会员 / 令牌无效 / FluxCloud 不可用的缓存时长：挡住反复带同一枚无效令牌的请求打到 FluxCloud。 */
const NON_MEMBER_TTL_MS = 60 * 1000;
/** 缓存条目上限，超出时淘汰最早写入的条目。 */
const MAX_ENTRIES = 50_000;
const BEARER = /^Bearer ([A-Za-z0-9._~+/-]{16,4096}=*)$/;

const verdicts = new Map<string, { member: boolean; until: number }>();
const inflight = new Map<string, Promise<boolean>>();

/** FluxCloud `GET /api/v1/me` 响应里的生效能力是否含下载不限流量。 */
export function isUnlimitedMember(me: unknown): boolean {
  return isRecord(me) && isRecord(me.entitlements) && me.entitlements[DOWNLOAD_UNLIMITED] === true;
}

function remember(key: string, member: boolean, now: number): void {
  verdicts.delete(key);
  verdicts.set(key, { member, until: now + (member ? MEMBER_TTL_MS : NON_MEMBER_TTL_MS) });
  if (verdicts.size > MAX_ENTRIES) {
    const oldest = verdicts.keys().next();
    if (!oldest.done) verdicts.delete(oldest.value);
  }
}

/** 请求带的 FluxCloud 访问令牌是否属于会员；没带令牌直接 false，不访问 FluxCloud。 */
export async function hasMemberToken(request: Request, ip: string, now = Date.now()): Promise<boolean> {
  const token = BEARER.exec(request.headers.get("authorization") ?? "")?.[1];
  if (!token) return false;
  const key = createHash("sha256").update(token).digest("base64url");
  const cached = verdicts.get(key);
  if (cached && cached.until > now) return cached.member;
  let pending = inflight.get(key);
  if (!pending) {
    pending = callUpstream("/api/v1/me", { method: "GET", headers: { Authorization: `Bearer ${token}` } }, ip)
      .then((res) => {
        const member = res.ok && isUnlimitedMember(res.body);
        remember(key, member, Date.now());
        return member;
      })
      .finally(() => inflight.delete(key));
    inflight.set(key, pending);
  }
  return pending;
}

/** 测试用：清空核验缓存。 */
export function resetMemberCache(): void {
  verdicts.clear();
  inflight.clear();
}
