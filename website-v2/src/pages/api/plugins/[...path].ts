/**
 * GET /api/plugins/:path — fluxdown-plugin-index 仓库静态资源同源代理。
 *
 * 插件市场页需加载插件索引仓库的 index.json（及可选的 per-version 分片）。
 * 浏览器只连本站（省 DNS/TLS 且大陆可达），服务端出口拉取并回传，
 * 配合 Cache-Control 让 CDN / 浏览器缓存吸收后续请求。
 *
 * 上游走 api.github.com 的 contents API（raw 媒体类型）而不是 raw.githubusercontent.com：
 * 源站在大陆，到 raw.githubusercontent.com 的 TLS 连接被重置，api.github.com 可达。
 * 有 GITHUB_TOKEN 时带上（5000/h），匿名仅 60/h。
 *
 * 安全：白名单路径（仅 index.json 与 plugins/<id>/<version>.json），
 * 拒绝路径穿越，不做开放代理。
 */

import type { APIRoute } from "astro";
import { GITHUB_TOKEN } from "astro:env/server";

export const prerender = false;

const CONTENTS_BASE = "https://api.github.com/repos/zerx-lab/fluxdown-plugin-index/contents";

/** 仅允许 index.json 或 plugins/<pluginId>/<version>.json（pluginId 形如 author@name） */
const ALLOWED_PATH = /^(index\.json|plugins\/[\w.@-]+\/[\w.-]+\.json)$/;

export const GET: APIRoute = async ({ params }) => {
  const path = params.path ?? "";
  if (!ALLOWED_PATH.test(path)) {
    return new Response("Not Found", { status: 404 });
  }

  let upstream: Response;
  try {
    upstream = await fetch(`${CONTENTS_BASE}/${path}?ref=main`, {
      headers: {
        Accept: "application/vnd.github.raw",
        "X-GitHub-Api-Version": "2022-11-28",
        ...(GITHUB_TOKEN ? { Authorization: `Bearer ${GITHUB_TOKEN}` } : {}),
      },
      signal: AbortSignal.timeout(15_000),
    });
  } catch {
    return new Response("Upstream Unreachable", { status: 502 });
  }
  if (!upstream.ok) {
    return new Response("Upstream Error", { status: upstream.status === 404 ? 404 : 502 });
  }

  // index.json 短缓存（新插件上架 5 分钟内可见）；per-version 分片内容随版本号
  // 变化、路径稳定（append-only），长缓存 + SWR 让 CDN 边缘直接命中。
  const cacheControl =
    path === "index.json"
      ? "public, max-age=300, stale-while-revalidate=3600"
      : "public, max-age=86400, stale-while-revalidate=604800";

  return new Response(upstream.body, {
    status: 200,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": cacheControl,
      "X-Proxy-Source": "api.github.com",
    },
  });
};
