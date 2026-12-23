/**
 * `SHA256SUMS*.txt` 由官网直接返回正文，不让客户端跳转去镜像或 GitHub。
 * 应用内更新每次检查都要先拿到校验值，拿不到整个检查就失败，而大陆网络常连不上 GitHub。
 * 文件从 CNB / GitHub 取，正文必须与 GitHub 元数据里的 sha256 一致才采用，所以镜像无法同时替换安装包与校验值。
 */
import { createHash } from "node:crypto";
import { cnbDownloadUrl } from "./cnb";
import type { DownloadAsset } from "./download-policy";

const CHECKSUM_FILE = /^SHA256SUMS(-[a-z]+)?\.txt$/;
const MAX_BYTES = 64 * 1024;
/** 更新器整个请求只等 15 秒，还要留出查元数据的时间。 */
const FETCH_TIMEOUT_MS = 3000;
const FAILURE_TTL_MS = 60_000;
const CAPACITY = 128;

/** 按 digest 缓存（内容不可变）；失败只缓存 `FAILURE_TTL_MS`。存 Promise 以合并并发请求。 */
const cache = new Map<string, { text: Promise<string | null>; until: number }>();

export function isChecksumFile(name: string): boolean {
  return CHECKSUM_FILE.test(name);
}

/** 校验和文件正文；GitHub 没给 digest（旧发布）或各来源都取不到一致的内容时为 `null`。 */
export function checksumText(tag: string, asset: DownloadAsset, useCnb: boolean): Promise<string | null> {
  const digest = asset.digest;
  if (!digest?.startsWith("sha256:") || asset.size > MAX_BYTES) return Promise.resolve(null);
  const hit = cache.get(digest);
  if (hit && Date.now() < hit.until) return hit.text;

  const entry = { text: load(tag, asset, digest, useCnb), until: Infinity };
  void entry.text.then((text) => {
    if (text === null) entry.until = Date.now() + FAILURE_TTL_MS;
  });
  cache.delete(digest);
  while (cache.size >= CAPACITY) cache.delete(cache.keys().next().value!);
  cache.set(digest, entry);
  return entry.text;
}

async function load(tag: string, asset: DownloadAsset, digest: string, useCnb: boolean): Promise<string | null> {
  const urls = useCnb
    ? [cnbDownloadUrl(tag, asset.name), asset.browser_download_url]
    : [asset.browser_download_url];
  for (const url of urls) {
    try {
      const response = await fetch(url, { signal: AbortSignal.timeout(FETCH_TIMEOUT_MS) });
      if (!response.ok) continue;
      const body = Buffer.from(await response.arrayBuffer());
      if (`sha256:${createHash("sha256").update(body).digest("hex")}` === digest) return body.toString("utf8");
    } catch {
      // 超时或网络错误：换下一个来源。
    }
  }
  return null;
}
