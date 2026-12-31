// 音视频分开的整文件：接口 JSON 里的 DASH 与 MSE 归因。纯函数。

import type { SourceBufferBinding } from "../../../fluxDown/page/bridge";
import type { DashManifest } from "../../../fluxDown/utils/dash-manifest";
import {
  buildMediaCandidates,
  isCompleteFragmentResource,
  isGenericFileKey,
  isMediaFragment,
  trackFileKey,
} from "../../../fluxDown/utils/media-candidates";
import type { DetectedResource } from "../../../fluxDown/utils/resource-types";
import { identify, withoutPart } from "../../src/features/browser/media/family";

export interface TrackItem {
  url: string;
  width?: number;
  height?: number;
  mime?: string;
  size?: number;
  audioUrl?: string;
  protected?: boolean;
  /** 只有声音的一项。 */
  kind?: "audio";
}

export interface TracksMessage {
  t: "tracks";
  /** 相同的是同一个视频的几种画质。 */
  group: string;
  durationMs?: number;
  items: TrackItem[];
  /** 归入这个视频的全部整文件 → 这一档实际上报的地址。只在脚本里用，不发给外壳。 */
  members?: [url: string, reported: string][];
}

const MAX_ITEMS = 32;
const MAX_GROUP = 128;
const MAX_TAP_URLS = 8;

export const isWeb = (url: unknown): url is string => typeof url === "string" && /^https?:\/\//i.test(url);

export const positive = (value: number | undefined): number | undefined =>
  value !== undefined && Number.isFinite(value) && value > 0 ? Math.round(value) : undefined;

const MEDIA_FILE = /^(.*)\.(?:mp4|m4s|m4v|m4a|webm|mkv|mov|flv|aac|opus|mp3|ogg)$/i;
/** 扩展的通用名单之外，只说画质或用途的名字。 */
const BARE_NAME = /^(?:\d{2,4}[pk]?|[fu]?hd|sd|4k|play|player|download|source)[-_]?\d{0,2}$/i;

/**
 * 一个整文件的身份。文件名足够具体时只看路径末两段：签名与 CDN 域名轮换后不变。通用的名字
 * （`audio.mp4`、没有扩展名的接口）要看主机与完整路径，连同不是签名的参数，否则两个视频会并成一个。
 */
export function trackKey(url: string): string {
  const key = trackFileKey(url);
  const name = MEDIA_FILE.exec(key.slice(key.lastIndexOf("/") + 1))?.[1];
  if (name !== undefined && !isGenericFileKey(key) && !BARE_NAME.test(name)) return key;
  return identify({ url: withoutPart(url), kind: "video" }).rendition;
}

/** FNV-1a。 */
function hash(text: string, seed: number): string {
  let value = seed;
  for (let at = 0; at < text.length; at++) value = Math.imul(value ^ text.charCodeAt(at), 0x01000193);
  return (value >>> 0).toString(16).padStart(8, "0");
}

/** 组名：同一个视频重复认出时不变；优先用各画质共用的音轨。 */
export function groupOf(url: string): string {
  const key = trackKey(url);
  return key.length <= MAX_GROUP ? key : `#${hash(key, 0x811c9dc5)}${hash(key, 0x01000193)}`;
}

const MAX_MEMBERS = 2000;

/** 已经归入某个视频的整文件（含没选中的编码与音轨）：不再单列，值是实际上报过的地址。 */
export class TrackOwners {
  private readonly owners = new Map<string, string>();

  add(members: readonly [url: string, reported: string][]): void {
    for (const [url, reported] of members) {
      this.owners.set(trackKey(url), reported);
      if (this.owners.size > MAX_MEMBERS) this.owners.delete(this.owners.keys().next().value as string);
    }
  }

  of(url: string): string | undefined {
    return this.owners.size === 0 ? undefined : this.owners.get(trackKey(url));
  }

  /** 归属了的不单独上报；带名字的那一条按上报过的地址补名字。 */
  listed(message: { url: string; title?: string }): boolean {
    const owner = this.of(message.url);
    return owner === undefined || (message.title !== undefined && owner === message.url);
  }

  clear(): void {
    this.owners.clear();
  }
}

/** 一份清单里每个视频（Period）一条消息：每种画质配最好的音轨；只有声音时给最好的那条。 */
export function manifestTracks(manifest: DashManifest, manifestUrl: string): TracksMessage[] {
  const candidates = buildMediaCandidates([], {
    manifests: [{ url: manifestUrl, manifest }],
    fallbackTitle: "video",
    key: (url) => url,
  });
  const out: TracksMessage[] = [];
  for (const candidate of candidates) {
    if (candidate.source !== "dash") continue;
    const items: TrackItem[] = [];
    const members = new Map<string, string>();
    for (const variant of candidate.variants) {
      if (!isWeb(variant.videoUrl) || items.length >= MAX_ITEMS) continue;
      const track = manifest.video.find((item) => item.url === variant.videoUrl);
      items.push({
        url: variant.videoUrl,
        width: positive(track?.width),
        height: positive(track?.height),
        mime: variant.mimeType,
        audioUrl: isWeb(variant.audioUrl) ? variant.audioUrl : undefined,
        protected: candidate.protected === true || undefined,
      });
      // 同一档的其他编码。
      for (const url of [variant.videoUrl, ...(variant.alternateUrls ?? [])]) members.set(url, variant.videoUrl);
    }
    const first = items[0];
    if (!first) continue;
    const period = manifest.video.find((track) => track.url === first.url)?.periodId;
    for (const track of manifest.video) {
      if (track.periodId === period && !members.has(track.url)) members.set(track.url, first.url);
    }
    for (const track of manifest.audio) {
      if (track.periodId === period) members.set(track.url, first.audioUrl ?? first.url);
    }
    out.push({ t: "tracks", group: groupOf(first.audioUrl ?? first.url), items, members: [...members] });
  }
  if (manifest.video.length > 0) return out;
  // 清单按码率降序排列。
  const audio = manifest.audio.find((track) => track.downloadable !== false && isWeb(track.url));
  if (!audio) return out;
  const item: TrackItem = { url: audio.url, mime: audio.mimeType, kind: "audio", protected: audio.protected };
  const members = manifest.audio.map((track): [string, string] => [track.url, audio.url]);
  return [{ t: "tracks", group: groupOf(audio.url), items: [item], members }];
}

/** 网页实际请求过的一个地址。 */
export interface Seen {
  url: string;
  mime?: string;
  size?: number;
}

export interface PairSources {
  bindings: readonly SourceBufferBinding[];
  seen(url: string): Seen | undefined;
  /** 只差签名参数的地址算同一个。 */
  key(url: string): string;
  /** 已经归属清单或播放列表的地址：不是独立的文件。 */
  owned(url: string): boolean;
}

/** 小于它的视频、音频只会是初始化段或分片（仅在知道大小时判断）。 */
const MIN_VIDEO_BYTES = 512 * 1024;
const MIN_AUDIO_BYTES = 128 * 1024;

/**
 * 播放器把两个整文件分别喂给视频与音频 SourceBuffer 时配成一对。轨道类型以「追加进哪个
 * SourceBuffer」为准。分片流每个 SourceBuffer 会出现许多地址，任一边多于一个就不配。
 */
export function pairOf({ bindings, seen, key, owned }: PairSources): { video: Seen; audio: Seen } | null {
  const tracks = { video: new Map<string, Seen>(), audio: new Map<string, Seen>() };
  for (const binding of bindings) {
    if (binding.kind === "unknown") continue;
    for (const url of binding.exact) {
      if (isWeb(url)) tracks[binding.kind].set(key(url), seen(url) ?? { url });
    }
  }
  if (tracks.video.size !== 1 || tracks.audio.size !== 1) return null;
  const [[videoKey, video]] = tracks.video;
  const [[audioKey, audio]] = tracks.audio;
  if (videoKey === audioKey || owned(video.url) || owned(audio.url)) return null;
  if (video.size !== undefined && video.size < MIN_VIDEO_BYTES) return null;
  if (audio.size !== undefined && audio.size < MIN_AUDIO_BYTES) return null;
  // `.m4s` 之类的地址要有整文件的证据；分开的音轨常常较小，跟着已经确认的视频走。
  const [complete, audioComplete] = [video, audio].map((item) =>
    isCompleteFragmentResource({ url: item.url, mimeType: item.mime, size: item.size ?? 0 } as DetectedResource),
  );
  if (isMediaFragment(video.url, video.mime) && !complete) return null;
  if (isMediaFragment(audio.url, audio.mime) && !complete && !audioComplete) return null;
  return { video, audio };
}

/** MSE 配成的一对；时长与画面尺寸取自正在放它的元素。 */
export function pairMessage(
  { video, audio }: { video: Seen; audio: Seen },
  playing: { videoWidth: number; videoHeight: number; durationMs?: number; encrypted: boolean },
): TracksMessage {
  const item: TrackItem = {
    url: video.url,
    width: positive(playing.videoWidth),
    height: positive(playing.videoHeight),
    mime: video.mime,
    size: video.size && audio.size ? video.size + audio.size : undefined,
    audioUrl: audio.url,
    protected: playing.encrypted || undefined,
  };
  return { t: "tracks", group: groupOf(audio.url), durationMs: playing.durationMs, items: [item] };
}

/**
 * 一个播放元素正在用的地址，给下载按钮。直接播放时就是它；MSE 时取归因到的地址，视频在前，
 * 分片换成所属的播放列表，认不出归属的分片不给。
 */
export function tapUrls(
  currentSrc: string,
  bindings: readonly SourceBufferBinding[],
  ownerOf: (url: string) => string | null,
): string[] {
  if (isWeb(currentSrc)) return [currentSrc];
  const urls = new Set<string>();
  for (const kind of ["video", "audio"] as const) {
    for (const binding of bindings) {
      if (binding.kind !== kind) continue;
      // 最近追加的在后，是当前这一档。
      for (let index = binding.exact.length - 1; index >= 0 && urls.size < MAX_TAP_URLS; index--) {
        const url = binding.exact[index];
        const owner = ownerOf(url) ?? (isMediaFragment(url) ? null : url);
        if (isWeb(owner)) urls.add(owner);
      }
    }
  }
  return [...urls];
}
