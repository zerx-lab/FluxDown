import { hlsSegmentDir, type HlsPlaylistInfo } from "./hls-playlist";
import { fileOffset, type HlsSegments } from "./hls-segments";
import type { DetectedResource } from "./resource-types";

type UrlKey = (url: string, pageUrl: string) => string;
type Owner = string | null;

function claim(index: Map<string, Owner>, key: string, owner: string): void {
  const previous = index.get(key);
  index.set(key, previous === undefined || previous === owner ? owner : null);
}

export type KeyLookup = { has(id: string): boolean };

// 同一份清单会参与多次徽标 / 浮钮更新。清单整份替换，换页或规则重编时重新计算去重键。
const indices = new WeakMap<HlsSegments, { key: UrlKey; pageUrl: string; keys: KeyLookup }>();

/** 站点去重规则只修改查询参数和片段。压缩分组的索引也只存文件名，避免重新展开长目录。 */
export function hlsSegmentKeys(playlist: HlsSegments, key: UrlKey, pageUrl: string): KeyLookup {
  const cached = indices.get(playlist);
  if (cached?.key === key && cached.pageUrl === pageUrl) return cached.keys;
  const urls = new Set(playlist.segmentUrls?.map((url) => key(url, pageUrl)));
  let keys: KeyLookup = urls;
  if (playlist.segmentGroups?.length) {
    const groups = new Map<string, Set<string>>();
    for (const { dir, files } of playlist.segmentGroups) {
      const names = new Set<string>();
      for (const file of files) {
        names.add(/[?#]/.test(file) ? key(dir + file, pageUrl).slice(dir.length) : file);
      }
      groups.set(dir, names);
    }
    keys = {
      has(id) {
        if (urls.has(id)) return true;
        const offset = fileOffset(id);
        return groups.get(id.slice(0, offset))?.has(id.slice(offset)) ?? false;
      },
    };
  }
  indices.set(playlist, { key, pageUrl, keys });
  return keys;
}

/** 同一主列表下的不同画质共享分片不会产生歧义。候选、淘汰和跨页保留共用正文证据。 */
export function hlsReferences(
  playlists: ReadonlyMap<string, HlsPlaylistInfo>,
  present: KeyLookup,
  key: UrlKey,
  pageUrl: string,
) {
  const parents = new Map<string, Owner>();
  for (const [parent, playlist] of playlists) {
    if (!present.has(parent)) continue;
    for (const url of playlist.children) {
      const child = key(url, pageUrl);
      if (child !== parent) claim(parents, child, parent);
    }
  }

  const segments: { owner: string; keys: KeyLookup }[] = [];
  for (const [url, playlist] of playlists) {
    const owner = parents.get(url) ?? url;
    if (present.has(owner) && (playlist.segmentUrls || playlist.segmentGroups)) {
      segments.push({ owner, keys: hlsSegmentKeys(playlist, key, pageUrl) });
    }
  }

  // null 表示多个主列表同时认领，不能任选一份绑定，也不能展示为独立视频。
  function segmentOwner(resource: DetectedResource, id: string): Owner | undefined {
    if (!segments.length) return undefined;
    const finalUrl = resource.finalUrl && key(resource.finalUrl, pageUrl);
    let match: string | undefined;
    for (const { owner, keys } of segments) {
      if (!keys.has(id) && !(finalUrl && keys.has(finalUrl))) continue;
      if (match !== undefined && match !== owner) return null;
      match = owner;
    }
    return match;
  }

  return { parents, segmentOwner };
}

/** 只为已有分片特征、缺少精确归属的资源提供目录回退。 */
export function hlsDirectoryOwner(
  playlists: ReadonlyMap<string, HlsPlaylistInfo>,
  present: KeyLookup,
  parents: ReadonlyMap<string, Owner>,
) {
  const directories = new Map<string, Owner>();
  for (const [url, playlist] of playlists) {
    const owner = parents.get(url) ?? url;
    if (!present.has(owner)) continue;
    for (const dir of playlist.segmentDirs) claim(directories, dir, owner);
  }
  const dirs = [...directories.keys()].sort((a, b) => b.length - a.length);
  return (url: string): Owner | undefined => {
    const dir = hlsSegmentDir(url);
    const prefix = dir && dirs.find((candidate) => dir.startsWith(candidate));
    return prefix ? directories.get(prefix) : undefined;
  };
}
