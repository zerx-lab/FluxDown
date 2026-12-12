/**
 * HLS 播放列表的关联线索（不用于下载：下载仍把播放列表 URL 交给引擎的 HLS 下载器）。
 *
 * 嗅探只看得到一条条独立请求：主播放列表、各档媒体播放列表、成百上千个分片。没有这些
 * 关联时，同一个视频会以「主列表 + 每档子列表」多行出现，分片落进「未找到播放清单」，
 * 播放元素也无法关联到候选（浮钮不出现）。
 */

export const HLS_MIME = "application/vnd.apple.mpegurl";

// MIME 只用于嗅探候选，浏览器接管文件时不能据此决定是否下载媒体。
const HLS_TYPES = new Set([
  HLS_MIME, "application/x-mpegurl", "application/mpegurl", "application/octet-stream-m3u8",
  "audio/mpegurl", "audio/x-mpegurl", "video/mpegurl", "video/x-mpegurl",
]);

export function isHlsMime(value?: string): boolean {
  return typeof value === "string" && HLS_TYPES.has(value.split(";", 1)[0].trim().toLowerCase());
}

/** 与引擎的 is_hls_url 一致，只检查路径，签名参数和片段不参与。 */
export function hasHlsExtension(url: string): boolean {
  return /^[^?#]*\.m3u8?(?:[?#]|$)/i.test(url);
}

/** 单份播放列表的关联信息。 */
export interface HlsPlaylistInfo {
  /** 主播放列表引用的子播放列表（各档视频、独立音轨 / 字幕、I 帧列表），绝对 URL。 */
  children: string[];
  /** 媒体播放列表的分片所在目录（`origin + 目录路径`，不含文件名）。 */
  segmentDirs: string[];
  /** 正文满足 HLS 结构校验。仅凭 URL / MIME 宽松提取的歌单引用不算。 */
  confirmed?: true;
  /** 正文明确列出的分片和初始化段。旧钩子 / 旧快照只有目录。 */
  segmentUrls?: readonly string[];
  /** 主播放列表的各档视频（EXT-X-STREAM-INF 属性）。 */
  variants?: HlsVariant[];
  /** 使用 SAMPLE-AES / 非 identity KEYFORMAT（FairPlay / Widevine 等 DRM），下载得到的是密文。 */
  protected?: boolean;
}

/** 主播放列表里的一档。 */
export interface HlsVariant {
  url: string;
  bandwidth?: number;
  width?: number;
  height?: number;
  frameRate?: number;
  codecs?: string;
  /** 引用了 EXT-X-MEDIA 音频组：单独下载这一档的媒体播放列表会没有声音。 */
  audioGroup?: boolean;
}

/** 一份已观察到的播放列表（url 为去重键）。 */
export interface HlsPlaylistEntry {
  url: string;
  playlist: HlsPlaylistInfo;
}

const MAX_CHILDREN = 64;
const MAX_SEGMENT_DIRS = 16;

// 同时限制条数与绝对化后的长度，防止较长的基址在每一行重复展开。
const MAX_SEGMENT_URLS = 4096;
const MAX_SEGMENT_CHARS = 384 * 1024;

class SegmentUrls {
  private readonly urls = new Set<string>();
  private chars = 0;

  add(url: string): void {
    if (this.urls.size >= MAX_SEGMENT_URLS || this.chars + url.length > MAX_SEGMENT_CHARS || this.urls.has(url)) return;
    this.urls.add(url);
    this.chars += url.length;
  }

  attach(info: HlsPlaylistInfo): void {
    if (this.urls.size) info.segmentUrls = [...this.urls];
  }
}

/** 直播滑窗前进时保留仍在资源表里的已播分片，避免它们重新变成直链。新窗口优先。 */
export function retainHlsSegments(playlist: HlsPlaylistInfo, observed: string[]): HlsPlaylistInfo {
  if (!playlist.segmentUrls || !observed.length) return playlist;
  const segments = new SegmentUrls();
  for (const url of playlist.segmentUrls) segments.add(url);
  for (const url of observed) segments.add(url);
  const merged = { ...playlist };
  segments.attach(merged);
  return merged;
}

function absolute(uri: string, baseUrl: string): string | null {
  try {
    const parsed = new URL(uri, baseUrl);
    return parsed.protocol === "http:" || parsed.protocol === "https:" ? parsed.href : null;
  } catch {
    return null;
  }
}

/** 分片目录键：`origin + pathname` 去掉文件名（保留结尾 `/`）。 */
export function hlsSegmentDir(url: string): string | null {
  try {
    const parsed = new URL(url);
    const slash = parsed.pathname.lastIndexOf("/");
    return `${parsed.origin}${parsed.pathname.slice(0, slash + 1)}`;
  } catch {
    return null;
  }
}

/** 标签属性里的 `URI="..."`。 */
function uriAttribute(line: string): string | null {
  const match = /(?:^|[:,])URI="([^"]*)"/.exec(line);
  return match ? match[1] : null;
}

/** `#TAG:A=1,B="x,y"` 的属性表（键大写）。 */
function attributes(line: string): Record<string, string> {
  const out: Record<string, string> = {};
  const body = line.slice(line.indexOf(":") + 1);
  const re = /([A-Z0-9-]+)=("[^"]*"|[^,]*)/gi;
  for (let m = re.exec(body); m; m = re.exec(body)) {
    out[m[1].toUpperCase()] = m[2].replace(/^"|"$/g, "");
  }
  return out;
}

function positiveNumber(value: string | undefined): number | undefined {
  const n = value === undefined ? NaN : Number(value);
  return Number.isFinite(n) && n > 0 ? n : undefined;
}

/** 加密方式是否为 DRM（AES-128 由下载器自行解密，不算）。 */
function isDrmKey(line: string): boolean {
  const attrs = attributes(line);
  const method = (attrs.METHOD ?? "").toUpperCase();
  if (method === "NONE" || method === "") return false;
  if (method.startsWith("SAMPLE-AES")) return true;
  const format = (attrs.KEYFORMAT ?? "identity").toLowerCase();
  return format !== "identity";
}

/**
 * 仅凭正文认定 HLS 时，普通 M3U 也有的 #EXTM3U 和 #EXTINF 不能单独作为证据。
 * 已由 URL / 响应头识别的清单仍允许从简化文本提取分片关联。
 */
export function parseHlsResponse(text: string, url: string, mime: string): HlsPlaylistInfo | null {
  return parseHlsPlaylist(text, url, { requireHlsTags: !hasHlsExtension(url) && !isHlsMime(mime) });
}

/** 已知播放列表只提取关联，嗅探未知响应还需验证主列表或媒体列表结构。 */
export function parseHlsPlaylist(
  text: string,
  baseUrl: string,
  { requireHlsTags = false } = {},
): HlsPlaylistInfo | null {
  if (!/^#EXTM3U[ \t]*(?:\r?\n|$)/.test(text.trimStart())) return null;
  const children = new Set<string>();
  const segmentDirs = new Set<string>();
  const segments = new SegmentUrls();
  function addSegment(url: string): void {
    const dir = hlsSegmentDir(url);
    if (dir) segmentDirs.add(dir);
    segments.add(url);
  }
  const variants: HlsVariant[] = [];
  let pendingVariant: Omit<HlsVariant, "url"> | null = null;
  let drm = false;
  let mediaTag = false;
  let pendingSegment = false;
  let hasSegment = false;
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line) continue;
    if (line.startsWith("#")) {
      if (!hasSegment && line.startsWith("#EXTINF:")) {
        pendingSegment = /^#EXTINF:\s*\d+(?:\.\d*)?\s*(?:,|$)/.test(line);
      }
      if (!mediaTag) {
        mediaTag = line === "#EXT-X-ENDLIST" || /^#EXT-X-(?:TARGETDURATION|MEDIA-SEQUENCE|VERSION):\s*\d+$/.test(line);
      }
      if (line.startsWith("#EXT-X-STREAM-INF:")) {
        const attrs = attributes(line);
        const resolution = /^(\d+)x(\d+)$/i.exec(attrs.RESOLUTION ?? "");
        const bandwidth = positiveNumber(attrs["AVERAGE-BANDWIDTH"]) ?? positiveNumber(attrs.BANDWIDTH);
        const frameRate = positiveNumber(attrs["FRAME-RATE"]);
        pendingVariant = {
          ...(bandwidth ? { bandwidth } : {}),
          ...(resolution ? { width: Number(resolution[1]), height: Number(resolution[2]) } : {}),
          ...(frameRate ? { frameRate } : {}),
          ...(attrs.CODECS ? { codecs: attrs.CODECS } : {}),
          ...(attrs.AUDIO ? { audioGroup: true } : {}),
        };
      } else if (line.startsWith("#EXT-X-MEDIA:") || line.startsWith("#EXT-X-I-FRAME-STREAM-INF:")) {
        const uri = uriAttribute(line);
        const url = uri ? absolute(uri, baseUrl) : null;
        if (url && children.size < MAX_CHILDREN) children.add(url);
      } else if (line.startsWith("#EXT-X-MAP:") || line.startsWith("#EXT-X-PART:")) {
        const uri = uriAttribute(line);
        const url = uri ? absolute(uri, baseUrl) : null;
        if (url) addSegment(url);
      } else if (line.startsWith("#EXT-X-KEY") || line.startsWith("#EXT-X-SESSION-KEY")) {
        if (isDrmKey(line)) drm = true;
      }
      continue;
    }
    const url = absolute(line, baseUrl);
    if (url && pendingSegment && !pendingVariant) hasSegment = true;
    pendingSegment = false;
    if (!url) {
      pendingVariant = null;
      continue;
    }
    if (pendingVariant) {
      if (children.size < MAX_CHILDREN) {
        children.add(url);
        variants.push({ url, ...pendingVariant });
      }
      pendingVariant = null;
      continue;
    }
    addSegment(url);
  }
  if (children.size === 0 && segmentDirs.size === 0) return null;
  const confirmed = children.size > 0 || (mediaTag && hasSegment);
  if (requireHlsTags && !confirmed) return null;
  const info: HlsPlaylistInfo = { children: [...children], segmentDirs: compactDirs([...segmentDirs]) };
  if (confirmed) info.confirmed = true;
  segments.attach(info);
  if (variants.length > 0) info.variants = variants;
  if (drm) info.protected = true;
  return info;
}

/**
 * 分片目录数超过上限（有的源每个分片单独一个目录）时，按 origin 收敛为公共目录前缀。
 * 公共前缀退化到站点根目录时不收敛（会把同站所有媒体都算进来），只保留前若干个目录。
 */
function compactDirs(dirs: string[]): string[] {
  if (dirs.length <= MAX_SEGMENT_DIRS) return dirs;
  const byOrigin = new Map<string, string[]>();
  for (const dir of dirs) {
    const origin = new URL(dir).origin;
    byOrigin.set(origin, [...(byOrigin.get(origin) ?? []), dir]);
  }
  const out: string[] = [];
  for (const [origin, group] of byOrigin) {
    let prefix = group[0];
    for (const dir of group) {
      while (!dir.startsWith(prefix)) prefix = prefix.slice(0, prefix.lastIndexOf("/", prefix.length - 2) + 1);
    }
    if (prefix.length > origin.length + 1) out.push(prefix);
    else out.push(...group.slice(0, MAX_SEGMENT_DIRS));
  }
  return out.slice(0, MAX_SEGMENT_DIRS);
}

function httpStrings(value: unknown, max: number): string[] {
  if (!Array.isArray(value)) return [];
  return value
    .filter((item): item is string => typeof item === "string" && /^https?:\/\//i.test(item))
    .slice(0, max);
}

function normalizeVariant(value: unknown): HlsVariant | null {
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  if (typeof record.url !== "string" || !/^https?:\/\//i.test(record.url)) return null;
  const num = (key: string): number | undefined => {
    const n = record[key];
    return typeof n === "number" && Number.isFinite(n) && n > 0 ? n : undefined;
  };
  const bandwidth = num("bandwidth");
  const width = num("width");
  const height = num("height");
  const frameRate = num("frameRate");
  return {
    url: record.url,
    ...(bandwidth ? { bandwidth } : {}),
    ...(width ? { width } : {}),
    ...(height ? { height } : {}),
    ...(frameRate ? { frameRate } : {}),
    ...(typeof record.codecs === "string" && record.codecs ? { codecs: record.codecs } : {}),
    ...(record.audioGroup === true ? { audioGroup: true } : {}),
  };
}

/** 校验跨边界传来的关联信息（页面世界可伪造事件，持久化快照可能是旧版本）。 */
export function normalizeHlsPlaylist(raw: unknown): HlsPlaylistInfo | null {
  if (!raw || typeof raw !== "object") return null;
  const record = raw as Record<string, unknown>;
  const children = httpStrings(record.children, MAX_CHILDREN);
  const segmentDirs = httpStrings(record.segmentDirs, MAX_SEGMENT_DIRS);
  if (children.length === 0 && segmentDirs.length === 0) return null;
  const variants = Array.isArray(record.variants)
    ? record.variants.slice(0, MAX_CHILDREN).map(normalizeVariant).filter((v): v is HlsVariant => v !== null)
    : [];
  const info: HlsPlaylistInfo = { children, segmentDirs };
  if (Array.isArray(record.segmentUrls)) {
    const segments = new SegmentUrls();
    for (const url of record.segmentUrls.slice(0, MAX_SEGMENT_URLS)) {
      if (typeof url === "string" && /^https?:\/\//i.test(url)) segments.add(url);
    }
    segments.attach(info);
  }
  if (variants.length > 0) info.variants = variants;
  if (record.confirmed === true) info.confirmed = true;
  if (record.protected === true) info.protected = true;
  return info;
}
