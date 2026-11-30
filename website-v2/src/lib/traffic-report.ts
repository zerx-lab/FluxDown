/**
 * 合作链接来源上报：官网服务端 → FluxCloud `POST /api/v1/site/traffic/hit`（公开端点，无需密钥）。
 *
 * 访客 IP 经 `X-Forwarded-For` 透传（同 cloud-proxy.ts）：FluxCloud 须把本站出口加入 FLUXCLOUD_TRUSTED_PROXIES，
 * 否则全部访客会被当成同一个 IP 去重 / 限次。
 * 未配置 FLUXCLOUD_API_BASE、上游不可达 / 超时 / 非 2xx / 畸形响应一律返回 null——
 * 来源统计是 best-effort，调用方只能据此放弃归因，不能让失败影响跳转或下载。
 */
import { cloudBase } from "./cloud-proxy";
import { isRecord } from "./is-record";
import { isTrafficSlug } from "./traffic-source";

export type TrafficHitKind = "visit" | "download";

export interface TrafficHit {
  /** FluxCloud 配置的落地路径（调用方仍须 `safeTargetPath` 校验）。 */
  target: string;
  /** 来源已启用；false = 来源被停用（链接照常可达，但不种 Cookie）。 */
  tracked: boolean;
}

export async function reportTrafficHit(
  slug: string,
  kind: TrafficHitKind,
  ip: string,
  timeoutMs: number,
): Promise<TrafficHit | null> {
  const base = cloudBase();
  if (!base || !isTrafficSlug(slug)) return null;
  try {
    const response = await fetch(`${base}/api/v1/site/traffic/hit`, {
      method: "POST",
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-Forwarded-For": ip,
      },
      body: JSON.stringify({ slug, kind }),
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (!response.ok) {
      await response.body?.cancel().catch(() => undefined);
      return null;
    }
    const body: unknown = await response.json();
    if (!isRecord(body) || typeof body.target !== "string" || typeof body.tracked !== "boolean") return null;
    return { target: body.target, tracked: body.tracked };
  } catch {
    // 超时 / 网络错误 / 非 JSON 体：统一视为「本次不归因」。
    return null;
  }
}
