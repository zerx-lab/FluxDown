/**
 * Release 下载入口（安装包仅 302，不代理文件流量；`SHA256SUMS*.txt` 直接返回正文，见 checksum-file.ts）。
 * 下载源优先级：CNB（中国大陆访客，浏览器与应用内更新）→ 123 云盘直链（仅应用内更新）→ dl-cn 镜像（中国大陆访客）→ GitHub。
 * 镜像都不能自己回退 GitHub，302 前必须确认镜像有该资产且大小与 GitHub 资产一致。
 * CNB（cnb.ts）不收流量费：只排除脚本 User-Agent，不要求读过清单、验证码、IPv4 或成本配额；同一 IP 短时间内
 * 重复请求同一文件视为 CNB 下载失败，改走后续来源（shouldTryCnb）。
 * 以下准入只针对 123 与 dl-cn：只发给像正常客户端的请求（24 小时内读过发布清单、非脚本 User-Agent，见 download-gate.ts）；
 * 浏览器等非更新器请求还须带验证码通行证 Cookie（ESA AI 验证码换取，见 download-pass.ts / pass.ts），
 * 更新器类请求只能经镜像拿当前更新清单里的资产（mirrorAssetAllowed）。
 * 大陆按边缘（阿里云 ESA）判定的访客国家（X-Client-Country = CN，见 client-ip.ts）判定，且须为 IPv4：
 * 镜像链接绑定访客 /24 网段（mirrorNetworkId），出了签发网段边缘即 403。
 * 镜像另受成本闸（checkMirrorQuota：每 IP 配额 + 全站每日预算 CN_CDN_DAILY_BUDGET_GB），超额回落 GitHub
 * 并带 `X-Download-Limit`。
 * 123 另外要求（不分地区）：≥ 0.6.0 更新器 User-Agent（isPan123Updater）、资产在当前更新清单里
 * （isUpdateAsset）、该 IP 未超签发配额（hasPan123Quota）；官网浏览器下载不走 123。
 * 会员（FluxCloud 能力 downloadUnlimited，见 download-member.ts）不受成本闸与 123 签发配额限制、也不计入，
 * 浏览器的会员通行证同时代替验证码通行证；会员走镜像的响应带 `X-Download-Member: 1`。
 * source=github：仅 GitHub；source=oss：大陆准入访客在镜像都不可用时返回 503（成本闸挡回的仍走 GitHub），其余同 auto。
 * 合作链接来源（`fd_src` Cookie，见 traffic-source.ts）：浏览器下载成功 302 后异步上报一次 download，不阻塞；更新器 UA 不报。
 */
import type { APIContext, APIRoute } from "astro";
import {
  CN_CDN_DAILY_BUDGET_GB, CNB_DOWNLOAD_ENABLED, DOWNLOAD_PASS_SECRET, GITHUB_TOKEN, GITHUB_REPO,
} from "astro:env/server";
import { cacheGeneration, getCached, setCached } from "@/lib/api-cache";
import { getClientCountry, getClientIp } from "@/lib/client-ip";
import { hasMemberPass, readDownloadPass, verifyDownloadPass } from "@/lib/download-pass";
import { reportTrafficHit } from "@/lib/traffic-report";
import { isCrawlerUserAgent, readTrafficSourceHeader } from "@/lib/traffic-source";
import { hasMemberToken } from "@/lib/download-member";
import {
  checkMirrorQuota,
  hasPan123Quota,
  isPan123Updater,
  isScriptUserAgent,
  isUpdateAsset,
  mayUseMirror,
  mirrorAssetAllowed,
  mirrorNetworkId,
  needsDownloadPass,
  recordCnbLink,
  recordMirrorLink,
  recordPan123Link,
  shouldTryCnb,
} from "@/lib/download-gate";
import { checksumText, isChecksumFile } from "@/lib/checksum-file";
import { cnbDownloadUrl, cnbHasAsset } from "@/lib/cnb";
import { cdnConfigured, cdnDownloadUrl, ossConfigured, presignOssHeadUrl, releaseObjectKey } from "@/lib/oss";
import { DownloadLookupCache } from "@/lib/download-cache";
import { createMirrorProbe } from "@/lib/download-probe";
import { pan123Configured, pan123DownloadUrl } from "@/lib/pan123";
import {
  DownloadLookupError,
  downloadRedirect,
  downloadSource,
  latestWithAsset,
  isGitHubDownloadUrl,
  ossUnavailable,
  transientGitHubStatus,
  type DownloadRelease,
  type MirrorLimit,
} from "@/lib/download-policy";

export const prerender = false;

const GITHUB_HEADERS: Record<string, string> = {
  Accept: "application/vnd.github+json",
  "X-GitHub-Api-Version": "2022-11-28",
  ...(GITHUB_TOKEN ? { Authorization: `Bearer ${GITHUB_TOKEN}` } : {}),
};
const ossHasAsset = createMirrorProbe((key) => presignOssHeadUrl(key, 60));

function releaseCache(): DownloadLookupCache<DownloadRelease[]> {
  const key = "download:lookup-cache:v2";
  let cache = getCached<DownloadLookupCache<DownloadRelease[]>>(key, Infinity);
  if (!cache) {
    cache = new DownloadLookupCache<DownloadRelease[]>();
    setCached(key, cache, cacheGeneration());
  }
  return cache;
}

async function loadReleases(tag: string): Promise<DownloadRelease[]> {
  let response: Response;
  try {
    response = await fetch(
      `https://api.github.com/repos/${GITHUB_REPO}/releases${
        tag ? `/tags/${encodeURIComponent(tag)}` : "?per_page=30"
      }`,
      { headers: GITHUB_HEADERS, signal: AbortSignal.timeout(8000) },
    );
  } catch {
    throw new DownloadLookupError("GitHub API network failure or timeout", true);
  }
  if (tag && response.status === 404) return [];
  if (!response.ok) {
    throw new DownloadLookupError(
      `GitHub API error ${response.status}`,
      transientGitHubStatus(response.status, response.headers),
    );
  }
  let body: string;
  try {
    // fetch 在响应头到达时就完成；同一 8s signal 也覆盖后续读体。
    body = await response.text();
  } catch {
    throw new DownloadLookupError("GitHub API response body interrupted or timed out", true);
  }
  // 读体与解析分开：完整响应中的 JSON/结构异常不能触发旧数据兜底。
  const data: unknown = JSON.parse(body);
  const releases = tag ? [data] : data;
  if (!Array.isArray(releases) || !releases.every(isRelease)) {
    throw new DownloadLookupError("Invalid GitHub release metadata", false);
  }
  if (tag && releases[0]?.tag_name !== tag) {
    throw new DownloadLookupError("GitHub release tag mismatch", false);
  }
  return releases;
}

function isRelease(value: unknown): value is DownloadRelease {
  if (!value || typeof value !== "object") return false;
  const r = value as DownloadRelease;
  return typeof r.tag_name === "string" && typeof r.draft === "boolean" &&
    typeof r.prerelease === "boolean" && Array.isArray(r.assets) &&
    r.assets.every((a) => a && typeof a.name === "string" &&
      Number.isSafeInteger(a.size) && a.size >= 0 &&
      typeof a.browser_download_url === "string" &&
      isGitHubDownloadUrl(a.browser_download_url, GITHUB_REPO));
}

function jsonError(status: number, error: string): Response {
  return new Response(JSON.stringify({ error }), {
    status,
    headers: { "Content-Type": "application/json", "Cache-Control": "no-store" },
  });
}

async function serveDownload({ params, url, request, clientAddress }: APIContext): Promise<Response> {
  const { filename } = params;
  if (!filename) return jsonError(400, "Missing filename");
  const tag = url.searchParams.get("tag")?.trim() || "";
  const source = downloadSource(url.searchParams.get("source"));
  const ip = getClientIp(request, clientAddress);
  const userAgent = request.headers.get("user-agent");
  const memberPass = !!DOWNLOAD_PASS_SECRET && hasMemberPass(DOWNLOAD_PASS_SECRET, request, ip);
  const hasPass = !DOWNLOAD_PASS_SECRET || memberPass ||
    verifyDownloadPass(DOWNLOAD_PASS_SECRET, readDownloadPass(request), ip);
  const admitted = source !== "github" && mayUseMirror(ip, userAgent, hasPass);
  const network = mirrorNetworkId(ip);
  const mainland = getClientCountry(request) === "CN";
  const wantsCnb = CNB_DOWNLOAD_ENABLED && source !== "github" && mainland &&
    !isScriptUserAgent(userAgent) && !isChecksumFile(filename);
  const wantsMirror = admitted && network !== null && mainland;
  const wantsPan123 = admitted && isPan123Updater(userAgent);
  let limit: MirrorLimit | null = null;

  try {
    const { value: releases, stale } = await releaseCache().lookup(
      tag ? `tag:${tag}` : "releases", () => loadReleases(tag),
    );
    const release = tag ? releases[0] : latestWithAsset(releases, filename);
    if (!release) {
      return jsonError(404, tag ? `Release "${tag}" not found` :
        `No published release contains asset "${filename}"`);
    }
    // 显式 tag 允许预发布，任何来源都禁止草稿。
    if (release.draft) return jsonError(403, `Release "${tag}" is a draft`);
    const asset = release.assets.find((a) => a.name === filename);
    if (!asset) {
      return jsonError(404, `Asset "${filename}" not found in release "${release.tag_name}"`);
    }

    if (source !== "github" && isChecksumFile(filename)) {
      const text = await checksumText(release.tag_name, asset, CNB_DOWNLOAD_ENABLED);
      if (text !== null) {
        return new Response(text, {
          headers: {
            "Content-Type": "text/plain; charset=utf-8",
            "Cache-Control": "private, no-cache",
            "X-Download-Source": "site",
          },
        });
      }
    }

    // 只有 GitHub 新鲜元数据确认的 tag + asset 才有资格获得镜像链接；探测结果按资产缓存。
    // 过期缓存只允许 GitHub 公共 URL：撤回/转草稿后由 GitHub 自身拒绝访问。
    if (!stale && wantsCnb) {
      const cnbAsset = `${release.tag_name}/${asset.name}`;
      const link = cnbDownloadUrl(release.tag_name, asset.name);
      if (shouldTryCnb(ip, cnbAsset, !needsDownloadPass(userAgent)) && await cnbHasAsset(link, asset.size)) {
        if (request.method !== "HEAD") recordCnbLink(ip, cnbAsset);
        return downloadRedirect(link, "cnb");
      }
    }
    if (!stale && (wantsPan123 || wantsMirror)) {
      const key = releaseObjectKey(release.tag_name, asset.name);
      // 只有更新器会带访问令牌，且只在拿镜像链接前核验一次（缓存见 download-member.ts）。
      const member = memberPass || await hasMemberToken(request, ip);
      if (wantsPan123 && pan123Configured && isUpdateAsset(release.tag_name, asset.name) &&
        (member || hasPan123Quota(ip))) {
        const link = await pan123DownloadUrl(key, asset.size);
        if (link) {
          if (!member) recordPan123Link(ip);
          return downloadRedirect(link, "pan123", false, null, member);
        }
      }
      if (wantsMirror && network !== null && cdnConfigured && ossConfigured) {
        const updater = !needsDownloadPass(userAgent);
        const quota = !mirrorAssetAllowed(userAgent, release.tag_name, asset.name)
          ? "asset"
          : member ? "ok" : checkMirrorQuota(ip, key, asset.size, updater, CN_CDN_DAILY_BUDGET_GB * 1e9);
        if (quota !== "ok") {
          limit = quota;
        } else if (await ossHasAsset(key, asset.size)) {
          if (!member) recordMirrorLink(ip, key, asset.size);
          return downloadRedirect(cdnDownloadUrl(key, network), "cdn", false, null, member);
        }
      }
    }
    if (source === "oss" && wantsMirror && !limit) return ossUnavailable();
    return downloadRedirect(asset.browser_download_url, "github", stale, limit);
  } catch (error) {
    if (source === "oss" && wantsMirror) return ossUnavailable();
    if (error instanceof DownloadLookupError && error.transient) {
      return jsonError(503, error.message);
    }
    return jsonError(500, "Download metadata lookup failed");
  }
}

/** 浏览器下载归因的上报时限；失败不影响下载，所以比 /go 宽松。 */
const TRAFFIC_REPORT_TIMEOUT_MS = 3000;

export const GET: APIRoute = async (context) => {
  const response = await serveDownload(context);
  const { request, clientAddress } = context;
  // 只在真正 302 出去的浏览器下载上归因：更新器 / 不带 UA 的旧版更新器 / 脚本与爬虫、HEAD 探测都不算。
  const source = readTrafficSourceHeader(request.headers.get("cookie"));
  const userAgent = request.headers.get("user-agent");
  if (
    source && response.status === 302 && request.method !== "HEAD" &&
    needsDownloadPass(userAgent) && !isCrawlerUserAgent(userAgent)
  ) {
    // fire-and-forget：来源统计是 best-effort，绝不阻塞 302；reportTrafficHit 自身不抛错，
    // 这里的 catch 只兜底意外，显式吞掉以免产生未处理的 rejection。
    void reportTrafficHit(source, "download", getClientIp(request, clientAddress), TRAFFIC_REPORT_TIMEOUT_MS)
      .catch(() => undefined);
  }
  return response;
};
