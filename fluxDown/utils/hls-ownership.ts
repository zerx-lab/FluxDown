import { hlsSegmentDir, type HlsPlaylistInfo } from "./hls-playlist";
import type { DetectedResource } from "./resource-types";

type UrlKey = (url: string, pageUrl: string) => string;
type Owner = string | null;

function claim(index: Map<string, Owner>, key: string, owner: string): void {
  const previous = index.get(key);
  index.set(key, previous === undefined || previous === owner ? owner : null);
}

// 同一份清单会参与多次徽标 / 浮钮更新。清单整份替换，换页或规则重编时重新计算去重键。
const indices = new WeakMap<readonly string[], { key: UrlKey; pageUrl: string; keys: Set<string> }>();

/** 播放列表的分片键供候选归属与标签页分片淘汰共用。 */
export function hlsSegmentKeys(urls: readonly string[], key: UrlKey, pageUrl: string): ReadonlySet<string> {
  const cached = indices.get(urls);
  if (cached?.key === key && cached.pageUrl === pageUrl) return cached.keys;
  const keys = new Set(urls.map((url) => key(url, pageUrl)));
  indices.set(urls, { key, pageUrl, keys });
  return keys;
}

/**
 * 归属以可展示的主列表为单位。同一主列表下的不同画质共享分片不会产生歧义。
 * URL 命中优先，只有自身带分片特征的资源才回退到最长目录前缀。
 */
export function hlsOwnership(
  playlists: ReadonlyMap<string, HlsPlaylistInfo>,
  present: ReadonlySet<string>,
  key: UrlKey,
  pageUrl: string,
  canInferSegment: (resource: DetectedResource) => boolean,
) {
  const parents = new Map<string, Owner>();
  for (const [parent, playlist] of playlists) {
    if (!present.has(parent)) continue;
    for (const url of playlist.children) {
      const child = key(url, pageUrl);
      if (child !== parent) claim(parents, child, parent);
    }
  }

  const segments: { owner: string; keys: ReadonlySet<string> }[] = [];
  const directories = new Map<string, Owner>();
  for (const [url, playlist] of playlists) {
    const owner = parents.get(url) ?? url;
    if (!present.has(owner)) continue;
    if (playlist.segmentUrls?.length) {
      segments.push({ owner, keys: hlsSegmentKeys(playlist.segmentUrls, key, pageUrl) });
    }
    for (const dir of playlist.segmentDirs) claim(directories, dir, owner);
  }
  const dirs = [...directories.keys()].sort((a, b) => b.length - a.length);

  // null 表示归属冲突。分片仍不可独立下载，也不能给任意一个播放器绑定清单。
  function segmentOwner(resource: DetectedResource): Owner | undefined {
    if (segments.length) {
      const url = key(resource.url, pageUrl);
      const finalUrl = resource.finalUrl && key(resource.finalUrl, pageUrl);
      let match: string | undefined;
      for (const { owner, keys } of segments) {
        if (!keys.has(url) && !(finalUrl && keys.has(finalUrl))) continue;
        if (match !== undefined && match !== owner) return null;
        match = owner;
      }
      if (match !== undefined) return match;
    }
    if (!dirs.length || !canInferSegment(resource)) return undefined;
    const dir = hlsSegmentDir(resource.url);
    const prefix = dir && dirs.find((candidate) => dir.startsWith(candidate));
    return prefix ? directories.get(prefix) : undefined;
  }

  return { parents, segmentOwner };
}
