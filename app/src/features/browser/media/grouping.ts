// 把一页里发现的资源归成列表的条目：同一个视频的几种画质与播放清单合成一项，主要内容与广告片段、短音效分开。
import { computeConfidence, type ResourceType } from "../../../shared/sniffing";
import type { PageResource } from "../component";
import { type Identity, identify, isPlaylist, isVague, kindOf, linesOf, type MediaKind, wholeFile } from "./family";

/** 一个资源，加上只算一次的归类结果。`family` 与 `rendition` 是归类实际用的：网页自己分了组的按组归。 */
export interface Source extends Identity {
  readonly resource: PageResource;
  /** 只按地址认出的结果。 */
  readonly identity: Identity;
  /** 音轨地址认出的画质；没有音轨时为 null。 */
  readonly audioAddress: string | null;
  readonly lines: number | null;
  /** 没有文件名，或文件名说不出是什么。 */
  readonly vague: boolean;
}

export interface MediaItem {
  /** 同一页里不变；勾选按它记。 */
  readonly key: string;
  readonly kind: MediaKind;
  /** 能选的画质或格式，最好的在前；至少一个。 */
  readonly sources: readonly Source[];
  readonly durationMs: number | null;
  /** 受 DRM 保护，下载不了。 */
  readonly protected: boolean;
  /** 主要内容；其余进「其他」。 */
  readonly main: boolean;
}

/** `known` 是同一个资源上一次的结果：地址与名字没变就不再分析。 */
export function sourceOf(reported: PageResource, known?: Source): Source {
  const resource = wholeFile(reported);
  const { url, kind, name, group, audioUrl, width, height } = resource;
  const last = known?.resource;
  const identity = known !== undefined && last?.url === url && last.kind === kind ? known.identity : identify(resource);
  return {
    resource,
    identity,
    family: group === null ? identity.family : `group|${kindOf(resource)}|${group}`,
    // 网页给的几种画质常只差在认不出的参数上，加上画面大小才分得开。
    rendition: group === null ? identity.rendition : `${identity.rendition}|${width}x${height}`,
    audioAddress:
      audioUrl === null
        ? null
        : known !== undefined && last?.audioUrl === audioUrl
          ? known.audioAddress
          : identify({ url: audioUrl, kind: "audio" }).rendition,
    lines: linesOf(resource),
    vague: known !== undefined && last?.name === name ? known.vague : name === null || isVague(name),
  };
}

/** 网页说明过它是哪个视频的画面或声音：单独观察到的同一个地址不再另列。 */
export const isTrack = ({ group, audioUrl }: PageResource): boolean => group !== null || audioUrl !== null;

/**
 * 去掉已经在某一组里的：网络请求里看到的画面轨没有声音，单独列出会被当成完整的视频。
 * 只凭别的条目的音轨地址收不走主框架的独立条目，否则广告框架能把正片收起来。
 */
function unclaimed(sources: readonly Source[]): readonly Source[] {
  const tracks = new Set<string>();
  const sounds = new Set<string>();
  for (const { resource, identity, audioAddress } of sources) {
    if (!isTrack(resource)) continue;
    tracks.add(resource.url).add(identity.rendition);
    if (resource.audioUrl !== null && audioAddress !== null) sounds.add(resource.audioUrl).add(audioAddress);
  }
  if (tracks.size === 0) return sources;
  return sources.filter(({ resource, identity }) => {
    const claimed = (addresses: ReadonlySet<string>) => addresses.has(resource.url) || addresses.has(identity.rendition);
    return isTrack(resource) || !(claimed(tracks) || (!resource.standalone && claimed(sounds)));
  });
}

// —— 主要内容 ——

/** 文件都是认得出扩展名的安装包、压缩包与文档，不设下限。 */
const TYPES: Record<PageResource["kind"], ResourceType> = {
  video: "video",
  audio: "audio",
  hls: "stream",
  dash: "stream",
  file: "document",
};

const SHORT_SOUND_MS = 10_000;
/** 这么长的视频总是主要内容。 */
const LONG_VIDEO_MS = 60_000;
/** 比页面上最长的视频短这么多倍，多半是广告或预览。 */
const MUCH_SHORTER = 5;
const SMALL_VIDEO = 10 * 1024 * 1024;
const MUCH_SMALLER = 20;
/** 画面比它还小的是统计用的占位视频。 */
const TINY_LINES = 120;

/** 一页里最长、最大的视频；片段是不是广告要和它们比。 */
interface Scale {
  durationMs: number;
  size: number;
}

const sizeOf = (sources: readonly Source[]): number => Math.max(-1, ...sources.map(({ resource }) => resource.size ?? -1));

function scaleOf(items: readonly Omit<MediaItem, "main">[]): Scale {
  const scale: Scale = { durationMs: 0, size: 0 };
  for (const { kind, sources, durationMs } of items) {
    if (kind !== "video") continue;
    // 清单不说时长；网页用它播放的几乎都是正片。
    const length = durationMs ?? (sources.some(({ resource }) => isPlaylist(resource)) ? Number.POSITIVE_INFINITY : 0);
    scale.durationMs = Math.max(scale.durationMs, length);
    scale.size = Math.max(scale.size, sizeOf(sources));
  }
  return scale;
}

function isMain({ kind, sources, durationMs }: Omit<MediaItem, "main">, scale: Scale): boolean {
  if (kind === "audio" && durationMs !== null && durationMs < SHORT_SOUND_MS) return false;
  if (kind === "video" && durationMs !== null && durationMs >= LONG_VIDEO_MS) return true;
  if (sources.every(({ resource }) => computeConfidence(TYPES[resource.kind], resource.size ?? -1, "webRequest") === "low")) return false;
  if (kind !== "video") return true;
  if (sources.every(({ lines }) => lines !== null && lines < TINY_LINES)) return false;
  if (durationMs !== null) return durationMs * MUCH_SHORTER > scale.durationMs;
  const size = sizeOf(sources);
  return size < 0 || size >= SMALL_VIDEO || size * MUCH_SMALLER > scale.size;
}

// —— 合并 ——

/** 清单里有全部画质，下载时再选；不知道线数时当作最好的。 */
const rank = ({ resource, lines }: Source): number => lines ?? (isPlaylist(resource) ? Number.MAX_SAFE_INTEGER : 0);

/** 画质高的在前；一样时整个文件比清单省事。 */
const byQuality = (left: Source, right: Source): number =>
  rank(right) - rank(left) ||
  Number(isPlaylist(left.resource)) - Number(isPlaylist(right.resource)) ||
  (right.resource.size ?? 0) - (left.resource.size ?? 0);

const sameLength = (left: number, right: number): boolean => Math.abs(left - right) <= Math.max(2_000, left * 0.02);

interface Part {
  durationMs: number | null;
  /** 画质 → 文件大小。 */
  sizes: Map<string, number>;
  sources: Source[];
}

/**
 * 同一种画面大小的两个文件（不只是签名不同），又不是配同一条音轨，就是两个视频。
 * 配同一条音轨的是帧率或编码不同的两档。
 */
const clashes = (left: Source, right: Source): boolean =>
  left.resource.width === right.resource.width &&
  left.resource.height === right.resource.height &&
  left.identity.rendition !== right.identity.rendition &&
  (left.audioAddress === null || left.audioAddress !== right.audioAddress);

/**
 * 名字相同，但时长明显不同，或同一种画质的大小不同，就不是同一个视频。
 * `grouped` 是网页自己分的组，不能全信，同一画质出现两个文件时也要分开。
 */
function split(family: readonly Source[], grouped: boolean): Source[][] {
  const parts: Part[] = [];
  for (const source of family) {
    const { rendition } = source;
    const { durationMs, size } = source.resource;
    let part = parts.find((other) => {
      const known = other.sizes.get(rendition);
      return (
        (durationMs === null || other.durationMs === null || sameLength(other.durationMs, durationMs)) &&
        (size === null || known === undefined || known === size) &&
        !(grouped && other.sources.some((member) => clashes(member, source)))
      );
    });
    if (part === undefined) {
      part = { durationMs, sizes: new Map(), sources: [] };
      parts.push(part);
    }
    part.durationMs ??= durationMs;
    if (size !== null) part.sizes.set(rendition, size);
    part.sources.push(source);
  }
  return parts.map(({ sources }) => sources);
}

const factsOf = ({ resource: { size, height, durationMs } }: Source): number =>
  Number(size !== null) + Number(height !== null) + Number(durationMs !== null);

/** 同一种画质换了签名或服务器又来一次：留资料最全的，一样时留最新的，签名还有效。 */
function distinct(sources: Source[]): Source[] {
  if (sources.length < 2) return sources;
  const kept = new Map<string, Source>();
  for (const source of sources) {
    const last = kept.get(source.rendition);
    if (last === undefined || factsOf(source) >= factsOf(last)) kept.set(source.rendition, source);
  }
  return [...kept.values()];
}

/** 按发现的先后列出。没有变化的条目沿用 `previous` 里的对象，界面上对应的行不用更新。 */
export function groupSources(sources: Iterable<Source>, previous: readonly MediaItem[]): MediaItem[] {
  const families = new Map<string, Source[]>();
  for (const source of unclaimed([...sources])) {
    const family = families.get(source.family);
    if (family === undefined) families.set(source.family, [source]);
    else family.push(source);
  }
  const items: Omit<MediaItem, "main">[] = [];
  /** 有画面的组；同组里只有声音的那一项是它的音轨。 */
  const videoGroups = new Set<string>();
  for (const [key, family] of families) {
    const group = family[0]?.resource.group ?? null;
    if (group !== null && kindOf(family[0]!.resource) === "video") videoGroups.add(group);
    for (const [index, part] of (family.length === 1 ? [family] : split(family, group !== null)).entries()) {
      const [first] = part;
      if (first === undefined) continue;
      const open = part.filter(({ resource }) => !resource.protected);
      const usable = distinct(open.length > 0 ? open : part);
      items.push({
        // 按最先发现的资源区分：时长与大小后来才知道、重新分过时，勾选不会换到另一个视频上。
        key: index === 0 ? key : `${key}#${first.resource.id}`,
        kind: kindOf(first.resource),
        sources: usable.length > 1 ? usable.sort(byQuality) : usable,
        durationMs: part.find(({ resource }) => resource.durationMs !== null)?.resource.durationMs ?? null,
        protected: open.length === 0,
      });
    }
  }
  const scale = scaleOf(items);
  const known = new Map(previous.map((item) => [item.key, item]));
  return items.map((item) => {
    const group = item.sources[0]?.resource.group ?? null;
    const soundtrack = item.kind === "audio" && group !== null && videoGroups.has(group);
    const next: MediaItem = { ...item, main: !soundtrack && isMain(item, scale) };
    const last = known.get(item.key);
    return last !== undefined && isSame(last, next) ? last : next;
  });
}

const isSame = (left: MediaItem, right: MediaItem): boolean =>
  left.main === right.main &&
  left.protected === right.protected &&
  left.durationMs === right.durationMs &&
  left.sources.length === right.sources.length &&
  left.sources.every((source, index) => source === right.sources[index]);

// —— 上限与次序 ——

/** 不知道大小时按每秒 250 KB 估计。 */
function weightOf({ sources, durationMs }: MediaItem): number {
  const size = sizeOf(sources);
  if (size >= 0) return size;
  if (durationMs !== null) return durationMs * 250;
  return sources.some(({ resource }) => isPlaylist(resource)) ? Number.POSITIVE_INFINITY : 0;
}

/** 放不下时丢掉哪些资源：先丢「其他」里最小的，勾选了的不丢。 */
export function leastLikely(items: readonly MediaItem[], picked: ReadonlySet<string>, excess: number): string[] {
  const candidates = items
    .filter((item) => !picked.has(item.key))
    .map((item) => ({ item, weight: weightOf(item) }))
    .sort((left, right) => Number(left.item.main) - Number(right.item.main) || (left.weight < right.weight ? -1 : Number(left.weight > right.weight)));
  const dropped: string[] = [];
  for (const { item } of candidates) {
    if (dropped.length >= excess) break;
    for (const { resource } of item.sources) dropped.push(resource.id);
  }
  return dropped;
}

export interface Arrangement {
  main: MediaItem[];
  other: MediaItem[];
}

/**
 * 面板开着时的次序。`shown` 是已经排在主要内容里的：留在原处，之后分到「其他」也不挪；
 * 新来的接在后面，一起来的里面受保护的排最后。
 */
export function arrange(items: readonly MediaItem[], shown: readonly string[]): Arrangement {
  const rest = new Map(items.map((item) => [item.key, item]));
  const main: MediaItem[] = [];
  for (const key of shown) {
    const item = rest.get(key);
    if (item === undefined) continue;
    main.push(item);
    rest.delete(key);
  }
  const fresh = [...rest.values()];
  main.push(...fresh.filter((item) => item.main && !item.protected), ...fresh.filter((item) => item.main && item.protected));
  return { main, other: fresh.filter((item) => !item.main) };
}
