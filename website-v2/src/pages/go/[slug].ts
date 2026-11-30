/**
 * 合作链接 `/go/<slug>`：302 到 FluxCloud 配置的落地页，并上报一次来源访问。
 *
 * - 非法 slug、未知来源、上游超时 / 不可用、未配置 `FLUXCLOUD_SITE_STATS_TOKEN` → 302 `/`、不设 Cookie。
 * - 来源已启用（`tracked`）时种 `fd_src` Cookie（30 天，最后一次来源覆盖），供下载与注册归因；已停用的来源只跳转。
 * - 爬虫 UA 与 HEAD 不上报、不设 Cookie，只回 `/`（落地页只能经上报接口取得，不为不计数的请求另开查询）。
 * - 响应一律 `no-store` + `noindex`：边缘（ESA）不得缓存，否则计数与 Cookie 都会丢。
 */
import type { APIRoute } from "astro";
import { withBase } from "@/lib/base";
import { getClientIp } from "@/lib/client-ip";
import { reportTrafficHit } from "@/lib/traffic-report";
import {
  TRAFFIC_SOURCE_COOKIE,
  TRAFFIC_SOURCE_COOKIE_OPTIONS,
  isCrawlerUserAgent,
  isTrafficSlug,
  safeTargetPath,
} from "@/lib/traffic-source";

export const prerender = false;

/** 上游超过此时限就放弃上报，访客照常落到首页，不让合作站来的人等 FluxCloud。 */
const REPORT_TIMEOUT_MS = 1500;

function redirect(path: string): Response {
  return new Response(null, {
    status: 302,
    headers: {
      Location: withBase(path),
      "Cache-Control": "no-store",
      "X-Robots-Tag": "noindex, nofollow",
    },
  });
}

export const GET: APIRoute = async ({ params, request, clientAddress, cookies }) => {
  const slug = params.slug;
  if (!isTrafficSlug(slug) || isCrawlerUserAgent(request.headers.get("user-agent"))) return redirect("/");

  const hit = await reportTrafficHit(slug, "visit", getClientIp(request, clientAddress), REPORT_TIMEOUT_MS);
  if (!hit) return redirect("/");
  if (hit.tracked) cookies.set(TRAFFIC_SOURCE_COOKIE, slug, { ...TRAFFIC_SOURCE_COOKIE_OPTIONS });
  return redirect(safeTargetPath(hit.target) ?? "/");
};

// 显式声明 HEAD：Astro 缺省会让 HEAD 走 GET 处理器，探测 / 预取请求会被误计为访问。
export const HEAD: APIRoute = () => redirect("/");
