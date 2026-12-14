/** fetch 与 XHR 共用的响应正文策略。URL 线索只决定读取成本，协议由正文解析器确认。 */
import { pathOf } from "@/rules/url";
import { hasHlsExtension, isHlsMime } from "@/utils/hls-playlist";
import { isHttpUrl, isSkippableCt, looksLikeJson, sniffManifestMagic } from "@/utils/media-sniff";
import type { ResourceType } from "@/utils/resource-types";

export const MAX_SNIFF_CL = 2 * 1024 * 1024;
export const MAX_SNIFF_READ = 512 * 1024;
export const SNIFF_PREFIX = 512;
export const GENERIC_BINARY_CT: ReadonlySet<string> = new Set([
  "application/octet-stream",
  "application/x-download",
  "application/force-download",
]);

const MEDIA_EXT_RE = /\.(?:m4s|ts|mp4|m4a|webm|aac)(?:[?#]|$)/i;
const MEDIA_MIME_RE = /^(?:video|audio)\//i;

/** MSE 来源归因保留查询参数中的文件名线索；正文决策只看路径。 */
export function isMediaResponse(url: string, ct: string): boolean {
  return MEDIA_MIME_RE.test(ct) || MEDIA_EXT_RE.test(url);
}

/** manifest 只探测清单，scan 还允许 DASH JSON 解析和内嵌媒体地址深扫。 */
export type BodySniffMode = "skip" | "manifest" | "scan";

export function bodySniffMode(
  url: string,
  ct: string,
  classify: (url: string, mime?: string) => ResourceType,
  contentLength?: number,
): BodySniffMode {
  if (contentLength !== undefined && contentLength > MAX_SNIFF_CL) return "skip";
  if (!isHttpUrl(url)) return "skip";
  const mime = ct.split(";", 1)[0].trim().toLowerCase();
  if (isSkippableCt(mime)) return "skip";
  // audio/mpegurl 等明确的清单类型优先；目录名不能让每个分片都被 clone。
  if (isHlsMime(mime) || mime === "application/dash+xml") return "scan";
  if (MEDIA_MIME_RE.test(mime)) return "skip";

  const path = pathOf(url);
  if (MEDIA_EXT_RE.test(path)) return "skip";
  if (hasHlsExtension(path) || /\.mpd$/i.test(path) || mime === "application/xml" || mime === "text/xml") {
    return "scan";
  }
  const type = classify("", ct);
  if (type === "video" || type === "audio" || type === "stream") return "skip";

  // DASH API 也会以通用 MIME 下发 JSON。只按路径匹配，保留完整响应 URL 供解析相对引用。
  if (/\/manifest(?:\/|$)/i.test(path) && mime !== "text/html") return "scan";
  if (/\/playlist\/?$/i.test(path) && (!mime || mime === "text/plain" || GENERIC_BINARY_CT.has(mime))) {
    return "manifest";
  }
  // 不扩大到 /playlist/chunk/123、/playlists、/manifest.webmanifest 等既有跳过范围。
  if (/\/(?:playlist|manifest)/i.test(path)) return "skip";
  return "scan";
}

/** 读取旁路副本。先解码前缀，再决定是否值得继续；watcher 必须读到流尾才可上报。 */
export async function readBounded(
  response: Response,
  maxBytes: number,
  maxReads: number,
  acceptPrefix?: (text: string) => boolean,
): Promise<{ text: string; complete: boolean } | null> {
  const reader = response.body?.getReader();
  if (!reader) return null;
  const decoder = new TextDecoder();
  let total = 0;
  let text = "";
  let complete = false;
  try {
    for (let i = 0; i < maxReads && total < maxBytes; i++) {
      const { done, value } = await reader.read();
      if (done) {
        complete = true;
        break;
      }
      const chunk = value.subarray(0, maxBytes - total);
      if (acceptPrefix && total < SNIFF_PREFIX && total + chunk.length >= SNIFF_PREFIX) {
        const end = SNIFF_PREFIX - total;
        text += decoder.decode(chunk.subarray(0, end), { stream: true });
        if (!acceptPrefix(text)) return null;
        text += decoder.decode(chunk.subarray(end), { stream: true });
      } else {
        text += decoder.decode(chunk, { stream: true });
      }
      total += chunk.length;
    }
    return { text: text + decoder.decode(), complete };
  } finally {
    // tee 的取消可能要等页面读完另一支，不能让旁路解析等待播放器。
    if (!complete) void reader.cancel().catch(() => {});
  }
}

export async function readSniffBody(response: Response, mode: Exclude<BodySniffMode, "skip">, ct: string) {
  const mime = ct.split(";", 1)[0].trim().toLowerCase();
  const probe = mode === "manifest" || !mime || GENERIC_BINARY_CT.has(mime);
  const acceptPrefix = (text: string) =>
    sniffManifestMagic(text) !== null || (mode === "scan" && (looksLikeJson(mime, text) || !text.trim()));
  const result = await readBounded(response, MAX_SNIFF_READ, 8, probe ? acceptPrefix : undefined);
  return result?.text;
}
