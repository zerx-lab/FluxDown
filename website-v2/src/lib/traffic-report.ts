/**
 * 合作链接来源上报：官网服务端 → FluxCloud `POST /api/v1/site/traffic/hit`（`X-Site-Token` 鉴权）。
 *
 * 未配置 `FLUXCLOUD_SITE_STATS_TOKEN`、上游不可达 / 超时 / 非 2xx / 畸形响应一律返回 null——
 * 来源统计是 best-effort，调用方只能据此放弃归因，不能让失败影响跳转或下载。
 */
import { FLUXCLOUD_SITE_STATS_TOKEN } from "astro:env/server";
import { cloudBase } from "./cloud-proxy";
import { isRecord } from "./is-record";
import { isTrafficSlug } from "./traffic-source";

export type TrafficHitKind = "visit" | "download";

export interface TrafficHit {
  /** FluxCloud 配置的落地路径（调用方仍须 `safeTargetPath` 校验）。 */
  target: string;
  /** 来源已启用并已计数；false = 来源被停用（链接照常可达，但不种 Cookie）。 */
  tracked: boolean;
}

export async function reportTrafficHit(
  slug: string,
  kind: TrafficHitKind,
  ip: string,
  timeoutMs: number,
): Promise<TrafficHit | null> {
  const base = cloudBase();
  if (!FLUXCLOUD_SITE_STATS_TOKEN || !base || !isTrafficSlug(slug)) return null;
  try {
    const response = await fetch(`${base}/api/v1/site/traffic/hit`, {
      method: "POST",
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-Site-Token": FLUXCLOUD_SITE_STATS_TOKEN,
      },
      body: JSON.stringify({ slug, kind, visitorIp: ip }),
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
