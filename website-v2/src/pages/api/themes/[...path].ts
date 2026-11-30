/**
 * GET /api/themes/:path — FluxCloud 云端主题同源代理（浏览器只连本站，服务端出口转发）。
 *
 * - `index.json` → FluxCloud `GET /api/v1/themes`：透传 `ETag` / `If-None-Match`（304 直通），缓存 60 秒。
 * - `<id>.json`（id 仅 `[a-z0-9]{1,32}`）→ `GET /api/v1/themes/{id}`：响应体直接是主题文件原文
 *   （`content` 字段）。同一 id 的内容随修订变化，调用方在 URL 带 `?rev=<revision>` 作缓存键；
 *   `rev` 只参与缓存键，不转发上游。`rev` 与上游当前修订一致时缓存 1 天（短 SWR，下架后很快失效），
 *   否则只缓存 5 分钟。
 * - 其余路径 404。访客 IP 经 `X-Forwarded-For` 透传（上游按访客限频）；失败映射见 `cloud-proxy.ts`。
 */

import type { APIRoute } from "astro";
import { getClientIp } from "@/lib/client-ip";
import { callUpstream, callUpstreamConditional, failureResponse, failure } from "@/lib/cloud-proxy";
import { isRecord } from "@/lib/is-record";

export const prerender = false;

const THEME_FILE = /^([a-z0-9]{1,32})\.json$/;

export const GET: APIRoute = async ({ params, request, clientAddress }) => {
  const path = params.path ?? "";
  const ip = getClientIp(request, clientAddress);

  if (path === "index.json") {
    const result = await callUpstreamConditional("/api/v1/themes", ip, request.headers.get("if-none-match"));
    if (!result.ok) return failureResponse(result);
    const headers: Record<string, string> = {
      "Cache-Control": "public, max-age=60",
      "X-Proxy-Source": "fluxcloud",
    };
    if (result.etag) headers.ETag = result.etag;
    if (result.notModified) return new Response(null, { status: 304, headers });
    return new Response(result.text, {
      status: 200,
      headers: { ...headers, "Content-Type": "application/json; charset=utf-8" },
    });
  }

  const id = THEME_FILE.exec(path)?.[1];
  if (!id) return new Response("Not Found", { status: 404 });

  const result = await callUpstream(`/api/v1/themes/${id}`, { method: "GET" }, ip);
  if (!result.ok) return failureResponse(result);
  const body = isRecord(result.body) ? result.body : undefined;
  const content = body?.content;
  if (typeof content !== "string") return failureResponse(failure(502, "upstream_invalid"));
  const revision = isRecord(body?.theme) ? body.theme.revision : undefined;
  const pinned = revision !== undefined && new URL(request.url).searchParams.get("rev") === String(revision);

  return new Response(content, {
    status: 200,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": pinned ? "public, max-age=86400, stale-while-revalidate=3600" : "public, max-age=300",
      "X-Proxy-Source": "fluxcloud",
    },
  });
};
