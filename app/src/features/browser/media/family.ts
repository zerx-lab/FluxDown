// 从地址认出是哪个内容、哪一种画质：去掉画质、格式与签名之后相同的，是同一个内容。
import type { PageResource } from "../component";

export type MediaKind = "video" | "audio" | "file";

export const kindOf = ({ kind }: Pick<PageResource, "kind">): MediaKind => (kind === "audio" || kind === "file" ? kind : "video");

export const isPlaylist = ({ kind }: Pick<PageResource, "kind">): boolean => kind === "hls" || kind === "dash";

const MEDIA_EXTENSIONS = new Set(
  "mp4 m4v m4s webm mkv mov flv avi 3gp wmv mpg mpeg ogv ts m3u8 mpd mp3 m4a aac flac ogg oga opus wav wma weba".split(" "),
);

/** `720p`、`1080p60`；前面可以紧挨着字母，如 `clip720p`。 */
const LINES = /(^|[^0-9])(\d{3,4})p\d{0,3}(?=$|[^a-z0-9])/gi;
/** 单独成段的画质、码率与编码。 */
const QUALITY =
  /(^|[^a-z0-9])(?:\d{3,4}x\d{3,4}|\d{2,5}k(?:bps|bit)?|[248]k|[hx]\.?26[45]|hevc|avc1?|av0?1|vp0?[89]|[lsm]d|f?hd|[qu]hd|hq|lq|mq|low|mid|medium|high)(?=$|[^a-z0-9])/gi;
/** 单独成段的常见高度，只对视频有意义。 */
const HEIGHT = /(^|[^a-z0-9])(?:144|240|360|480|540|576|720|1080|1440|2160|4320)(?=$|[^a-z0-9])/gi;
const SEPARATORS = /[\s_.\-~+()[\]]+/g;

/** 播放清单常用的文件名，说明不了内容，内容由所在目录区分。 */
const PLAYLIST_NAME = /^(?:index|master|manifest|playlist|main|prog_index|chunklist\w*|stream|play|default|hls|dash)$/i;
/** 只说明封装方式的目录。 */
const PACKAGING = /^(?:hls|dash|cmaf|mp4)$/i;
/** 不同的内容也常用的文件名：这时地址里的参数才说得清是哪一个。 */
const VAGUE_NAME = /^(?:index|video|audio|playlist|master|manifest|stream|media|main|output|file|default|track|play|player|download|source|videoplayback)_?\d{0,2}$/i;
/** 每次请求都会变的签名与有效期。 */
const SIGNATURE_PARAM =
  /^(?:.*(?:token|sign|signature|secret|expires?|nonce|policy|deadline)|sig|upsig|auth|auth_?key|hash|hmac|key-pair-id|x-amz-.*|hdnts|hdnea|exp|(?:ws|tx)time)$/i;
/** 有的网站用来放签名的时间，有的用作内容的编号。 */
const SHORT_PARAM = /^(?:e|t|ts|st|time)$/i;
/** 只表示画质与格式。 */
const QUALITY_PARAM = /^(?:quality|q|res|resolution|height|width|w|h|bitrate|br|itag|format|definition|mime|clen|dur|lmt)$/i;
/** 播放器分段取同一个文件时加的字节位置，以及低延迟直播等清单更新时加的序号。 */
const PART_PARAM = /^(?:(?:range|bytestart|byteend|rn|rbuf)=[\d-]*|_hls_(?:msn|part|skip)=.*)$/i;

function withoutQuality(text: string, video: boolean): string {
  let rest = text.replace(LINES, "$1").replace(QUALITY, "$1");
  if (video) rest = rest.replace(HEIGHT, "$1");
  return rest.replace(SEPARATORS, "_").replace(/^_|_$/g, "");
}

const nameOf = (param: string): string => param.split("=", 1)[0] ?? "";

function withoutSignature(params: readonly string[]): string[] {
  const isMark = (param: string) => SIGNATURE_PARAM.test(nameOf(param));
  const isShort = (param: string) => SHORT_PARAM.test(nameOf(param));
  // `t=12` 单独出现时多半是编号，和别的签名参数一起出现才是时间。
  const signed = params.filter((param) => isMark(param) || isShort(param)).length > 1;
  return params.filter((param) => !isMark(param) && !(signed && isShort(param)));
}

/** 换成整个内容的地址。只取一段时报告的是这一段的大小，播放清单报告的是清单自己的，都不能当作内容的大小。 */
export function wholeFile(resource: PageResource): PageResource {
  if (resource.kind === "file") return resource;
  const url = withoutPart(resource.url);
  const audioUrl = resource.audioUrl === null ? null : withoutPart(resource.audioUrl);
  const size = url === resource.url && !isPlaylist(resource) ? resource.size : null;
  if (url === resource.url && audioUrl === resource.audioUrl && size === resource.size) return resource;
  return { ...resource, url, audioUrl, size };
}

/** 去掉只取一段的参数。 */
export function withoutPart(url: string): string {
  const start = url.indexOf("?");
  if (start < 0) return url;
  const params = url.slice(start + 1).replace(/#.*$/, "").split("&");
  const kept = params.filter((param) => !PART_PARAM.test(param));
  if (kept.length === params.length) return url;
  return url.slice(0, start) + (kept.length === 0 ? "" : `?${kept.join("&")}`);
}

export interface Identity {
  /** 相同的是同一个内容。 */
  readonly family: string;
  /** 连画质也相同：只是签名变了，或由另一台服务器提供。 */
  readonly rendition: string;
}

/** 网址看不出时宁可分开：多列一行，好过把两个视频并成一个。 */
export function identify(resource: Pick<PageResource, "url" | "kind">): Identity {
  const { url } = resource;
  const kind = kindOf(resource);
  const parsed = /^https?:\/\/([^/?#]*)([^?#]*)(?:\?([^#]*))?/i.exec(url);
  if (kind === "file" || parsed === null) return { family: `${kind}|${url}`, rendition: url };
  const [, host = "", path = "", query = ""] = parsed;
  const folders = path.split("/").filter((part) => part !== "");
  const file = folders.pop() ?? "";
  const extension = extensionOf(file);
  const isMedia = MEDIA_EXTENSIONS.has(extension);
  const name = withoutQuality(isMedia ? file.slice(0, -extension.length - 1) : file, kind === "video");
  const place = folders.map((part) => withoutQuality(part, kind === "video")).filter((part) => part !== "" && !PACKAGING.test(part));
  const named = name !== "" && name !== place.at(-1) && !(isPlaylist(resource) && PLAYLIST_NAME.test(name));
  if (named) place.push(name);
  const clear = isMedia && place.length > 0 && !VAGUE_NAME.test(place.at(-1) ?? "");
  const params = query.split("&").filter((param) => param !== "");
  const quality = params.filter((param) => QUALITY_PARAM.test(nameOf(param)));
  const others = params.filter((param) => !QUALITY_PARAM.test(nameOf(param)));
  const lasting = withoutSignature(others);
  // 播放接口的地址里可能只有令牌，这时它就是内容的编号。
  const content = clear ? [] : lasting.length > 0 || isMedia ? lasting : others;
  // 同一份内容常由编号不同的几台服务器提供。
  const server = host.toLowerCase().replace(/\d+/g, "");
  return {
    family: [kind, server, place.join("/"), content.sort().join("&")].join("|"),
    rendition: `${server}${path}?${[...content, ...quality].sort().join("&")}`,
  };
}

/** 小写，不含点；没有时为空。 */
export function extensionOf(file: string): string {
  const dot = file.lastIndexOf(".");
  return dot > 0 ? file.slice(dot + 1).toLowerCase() : "";
}

/** 画面的线数，如 1080；竖屏视频按短边算。网页没有给出时从地址里认。 */
export function linesOf(resource: PageResource): number | null {
  const { url, width, height } = resource;
  if (height !== null) return width === null ? height : Math.min(width, height);
  if (kindOf(resource) !== "video") return null;
  const path = url.replace(/[?#].*$/, "").split("/").slice(-2).join("/");
  const written =
    /(?:^|[^0-9])(\d{3,4})p\d{0,3}(?=$|[^a-z0-9])/i.exec(path) ??
    /(?:^|[^a-z0-9])\d{3,4}x(\d{3,4})(?=$|[^a-z0-9])/i.exec(path) ??
    /(?:^|[^a-z0-9])(144|240|360|480|540|576|720|1080|1440|2160|4320)(?=$|[^a-z0-9])/i.exec(path);
  return written === null ? null : Number(written[1]);
}

/** 文件名说不出是什么：通用的名字、编号、哈希，或者只有画质。 */
export function isVague(name: string): boolean {
  const extension = extensionOf(name);
  const base = MEDIA_EXTENSIONS.has(extension) ? name.slice(0, -extension.length - 1) : name;
  const rest = withoutQuality(base, true);
  // 有连着的几个字母或非拉丁文字，才像是给人看的名字。
  return !/[a-z]{3}|[^\x00-\x7f]/i.test(rest) || VAGUE_NAME.test(rest) || /^[0-9a-f_]{16,}$/i.test(rest);
}
