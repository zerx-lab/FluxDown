import { HLS_MIME, hasHlsExtension, isHlsMime, type HlsPlaylistInfo } from "@/utils/hls-playlist";
import { hlsSegmentKeys } from "@/utils/hls-ownership";
import { isCompleteFragmentResource, isMediaFragment } from "@/utils/media-candidates";
import type { DetectedResource } from "@/utils/resource-types";
import type { ViewModelInput } from "./view-model";

type PlaylistContext = Pick<ViewModelInput,
  "resources" | "hlsPlaylists" | "elements" | "retiredElements" | "engine" | "pageUrl"
>;

export function needsPlaylistEvidence(resource: DetectedResource): boolean {
  return !!resource.isAttachment && resource.type === "stream" && !hasHlsExtension(resource.url);
}

/**
 * 无后缀的歌单附件默认保存文件。在候选聚合前划分，防止普通歌单认领同页的独立资源。
 * 只修改视图副本，响应头、清单正文和播放器证据可以按任意顺序到达。
 */
export function resolvePlaylistAttachments(input: PlaylistContext): DetectedResource[] {
  const { resources, hlsPlaylists, engine, pageUrl } = input;
  if (!resources.some(needsPlaylistEvidence)) return resources;

  const key = (url: string) => engine.dedupeKey(url, pageUrl);
  const playlists = new Map(hlsPlaylists.map(({ url, playlist }) => [key(url), playlist]));
  const manifestUrls = new Set<string>();
  for (const playlist of playlists.values()) {
    for (const child of playlist.children) manifestUrls.add(key(child));
  }

  // 只接受明确指向该资源的证据。时间邻近、同目录或页面恰好只有一个播放器都不足以确认。
  const elements = [...input.elements, ...input.retiredElements];
  const appended = new Set<string>();
  for (const element of elements) {
    if (element.currentSrc) manifestUrls.add(key(element.currentSrc));
    for (const binding of element.bindings) {
      for (const url of binding.exact) appended.add(key(url));
    }
  }

  function hasObservedSegment(playlist: HlsPlaylistInfo): boolean {
    const referenced = hlsSegmentKeys(playlist, engine.dedupeKey, pageUrl);
    for (const id of appended) if (referenced.has(id)) return true;
    return resources.some((r) =>
      r.detectedBy === "webRequest" && referenced.has(r.id) &&
      isMediaFragment(r.url, r.mimeType) && !isCompleteFragmentResource(r),
    );
  }

  return resources.map((resource) => {
    if (!needsPlaylistEvidence(resource)) return resource;
    const id = key(resource.url);
    const playlist = playlists.get(id);
    if (!playlist && !isHlsMime(resource.mimeType)) return resource;

    const manifest = playlist?.confirmed || playlist?.protected || playlist?.children.length || manifestUrls.has(id);
    const bound = appended.has(id) || (resource.elementKey && elements.some((e) => e.key === resource.elementKey));
    if (manifest || bound || (playlist && hasObservedSegment(playlist))) {
      return { ...resource, mimeType: HLS_MIME };
    }
    return { ...resource, type: "other" };
  });
}
