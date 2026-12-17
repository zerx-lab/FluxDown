import type { CandidateRow } from "@/background/protocol";

export interface YoutubePreview {
  videoId: string;
  title: string;
  variants: Array<{ id: string; label: string; size: number }>;
}

export type YoutubePreviewFailure =
  | "changed" | "disconnected" | "unsupported" | "plugin" | "verification"
  | "restricted" | "unavailable" | "solver" | "failed" | "remote";

export type YoutubePreviewResult =
  | { ok: true; preview: YoutubePreview }
  | { ok: false; reason: YoutubePreviewFailure };

export const YOUTUBE_PLUGIN = "fluxdown@youtube-down";

const VIDEO_ID = /^[a-zA-Z0-9_-]{11}$/;
const QUALITY = /^(?:[1-9][0-9]{0,4}|audio)$/;

/** Only single-video pages covered by the YouTube resolver, never a playlist or a CDN fragment. */
export function youtubeVideoId(url: string): string | null {
  let page: URL;
  try {
    page = new URL(url);
  } catch {
    return null;
  }
  if (page.protocol !== "https:" || page.username || page.password || page.port) return null;
  const [, kind, pathId] = page.pathname.split("/");
  let id: string | null;
  if (page.hostname === "youtu.be") id = kind;
  else if (page.hostname === "www.youtube-nocookie.com" && kind === "embed") id = pathId;
  else if (/^(?:(?:www|m|music)\.)?youtube\.com$/.test(page.hostname)) {
    if (kind === "watch") id = page.searchParams.get("v");
    else if (kind === "shorts" || kind === "live" || kind === "embed") id = pathId;
    else return null;
  } else return null;
  return id && VIDEO_ID.test(id) ? id : null;
}

export function youtubeCandidate(rows: CandidateRow[], pageUrl: string): CandidateRow | undefined {
  const id = youtubeVideoId(pageUrl);
  if (!id) return undefined;
  return rows.find(({ candidate: c }) => c.downloadable && !c.protected && !c.browserOnly &&
    c.variants.length === 1 && youtubeVideoId(c.variants[0].videoUrl) === id);
}

/** Rebuild from the video id: never forward playlist, tracking or pre-existing selection parameters. */
export function youtubeQualityUrl(pageUrl: string, quality: string): string {
  const videoId = youtubeVideoId(pageUrl);
  if (!videoId || (quality !== "preview" && !QUALITY.test(quality))) throw new Error("Invalid YouTube selection");
  return `https://www.youtube.com/watch?v=${videoId}&fluxdown_quality=${quality}`;
}

/** Keep only the matching plugin's display metadata. Never pass resolver URLs or headers to a frame. */
export function parseYoutubePreview(value: unknown, videoId: string): YoutubePreview | null {
  if (!value || typeof value !== "object" || !VIDEO_ID.test(videoId)) return null;
  const data = value as Record<string, unknown>;
  if (data.pluginId !== YOUTUBE_PLUGIN || data.error ||
      !Array.isArray(data.items) || data.items.length !== 1) return null;
  const item = data.items[0];
  if (item?.id !== videoId) return null;
  return youtubePreviewFields(videoId, data.name, item.variants);
}

export function youtubePreviewFields(videoId: string, title: unknown, options: unknown): YoutubePreview | null {
  if (typeof title !== "string" || !Array.isArray(options) || !options.length || options.length > 50) return null;
  const variants: YoutubePreview["variants"] = [];
  for (const entry of options) {
    if (!entry || typeof entry.id !== "string" || !QUALITY.test(entry.id) ||
        typeof entry.label !== "string" || !entry.label.trim() || variants.some(v => v.id === entry.id)) return null;
    variants.push({ id: entry.id, label: entry.label, size: Number.isSafeInteger(entry.size) && entry.size > 0 ? entry.size : 0 });
  }
  return { videoId, title, variants };
}

/** 插件错误可能含堆栈、请求地址或服务端原文。只把已知类别发回页面。 */
export function youtubePreviewResult(value: unknown, videoId: string): YoutubePreviewResult {
  const preview = parseYoutubePreview(value, videoId);
  if (preview) return { ok: true, preview };
  if (value && typeof value === "object") {
    const { error, pluginId, items } = value as Record<string, unknown>;
    if (typeof error === "string" && error) {
      if (/不是机器人|not a bot/i.test(error)) return { ok: false, reason: "verification" };
      if (/视频受限|private video|members-only|confirm your age/i.test(error)) return { ok: false, reason: "restricted" };
      if (/不可用|直播尚未结束|直播回放仍在处理/.test(error)) return { ok: false, reason: "unavailable" };
      if (/求解|播放器解析失败|Maximum call stack size exceeded/.test(error)) return { ok: false, reason: "solver" };
    } else if (pluginId !== YOUTUBE_PLUGIN || (Array.isArray(items) && !items.length)) {
      return { ok: false, reason: "plugin" };
    }
  }
  return { ok: false, reason: "failed" };
}

export function youtubeQualityRow(row: CandidateRow, preview: YoutubePreview, playingHeight?: number): CandidateRow {
  const page = row.candidate.variants[0].videoUrl;
  return {
    ...row,
    playingVariantId: preview.variants.find(v => v.id === String(playingHeight))?.id ?? null,
    candidate: {
      ...row.candidate,
      title: preview.title || row.candidate.title,
      variants: preview.variants.map(({ id, label, size }) => ({
        id, label, videoUrl: youtubeQualityUrl(page, id), fileSize: size,
      })),
    },
  };
}
