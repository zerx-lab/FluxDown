import { expect, test } from "bun:test";
import type { CandidateRow } from "@/background/protocol";
import { parseYoutubePreview, youtubeCandidate, youtubePreviewResult, youtubeQualityRow, youtubeQualityUrl, youtubeVideoId } from "./youtube-quality";

const id = "v6Db0r0L1UU";
const page = `https://www.youtube.com/watch?v=${id}&list=PL123&t=42&fluxdown_quality=audio#part`;
const next = "https://www.youtube.com/shorts/abcdefghijk";
const row: CandidateRow = {
  elementKey: "f1:1", playingVariantId: "original", binding: "declared", ruleIds: ["official.youtube.watch-page"],
  candidate: {
    id: "page", title: "page", type: "video", source: "direct", pageUrl: page, downloadable: true,
    rawResourceIds: [page], fragmentCount: 0, variants: [{ id: "original", label: "original", videoUrl: page }],
  },
};
const video = { id: "1080", label: "1080p60 · VP9", size: 12000 };
const audio = { id: "audio", label: "AAC", size: 0 };
const manifest = { pluginId: "fluxdown@youtube-down", name: "Video", items: [{ id, variants: [video, audio] }] };

test("watch, shorts and replays send only the current video and the selected quality", () => {
  for (const link of [page, `https://m.youtube.com/shorts/${id}`, `https://www.youtube.com/live/${id}`, `https://music.youtube.com/watch?v=${id}`]) {
    expect(youtubeQualityUrl(link, "preview")).toBe(`https://www.youtube.com/watch?v=${id}&fluxdown_quality=preview`);
    expect(youtubeCandidate([row], link)).toBe(row);
  }
  for (const link of ["https://www.youtube.com/playlist?list=PL123", `https://youtube.com.evil.test/watch?v=${id}`,
    "https://youtube.com/watch?v=short", `https://googlevideo.com/videoplayback?v=${id}`, "blob:bad"]) {
    expect(youtubeVideoId(link)).toBeNull();
  }
  expect(() => youtubeQualityUrl(page, "720&v=abcdefghijk")).toThrow();
});

test("navigation and restricted players cannot reuse the old video", () => {
  expect(youtubeCandidate([row], next)).toBeUndefined();
  expect(parseYoutubePreview(manifest, youtubeVideoId(next)!)).toBeNull();
  for (const flags of [{ protected: true }, { browserOnly: true }, { downloadable: false }]) {
    expect(youtubeCandidate([{ ...row, candidate: { ...row.candidate, ...flags } }], page)).toBeUndefined();
  }
});

test("display real options, not transport data; selecting audio or video pins the exact id", () => {
  const result = parseYoutubePreview({ ...manifest, items: [{ id, variants: [{ ...video, url: "private" }, audio] }] }, id);
  expect(result).toEqual({ videoId: id, title: "Video", variants: [video, audio] });
  const menu = youtubeQualityRow(row, result!, 1080);
  expect(menu.playingVariantId).toBe("1080");
  expect(menu.candidate.variants).toEqual([
    { id: "1080", label: video.label, fileSize: 12000, videoUrl: `https://www.youtube.com/watch?v=${id}&fluxdown_quality=1080` },
    { id: "audio", label: audio.label, fileSize: 0, videoUrl: `https://www.youtube.com/watch?v=${id}&fluxdown_quality=audio` },
  ]);
  expect(youtubeQualityRow(row, result!, 720).playingVariantId).toBeNull();
});

test("plugin errors expose only the failure category, even when the host omitted the plugin ID", () => {
  for (const [error, reason] of [
    ["YouTube 要求验证「不是机器人」", "verification"],
    ["视频受限（私享 / 会员 / 年龄限制）", "restricted"],
    ["视频在当前地区不可用（地区限制）", "unavailable"],
    ["直播尚未结束，结束后可下载回放", "unavailable"],
    ["YouTube 播放器求解异常：Maximum call stack size exceeded", "solver"],
    ["unexpected plugin exception", "failed"],
  ]) {
    const data = { pluginId: "", items: [], error: `插件运行时错误: Error: ${error}\\n at extract (private)` };
    expect(youtubePreviewResult(data, id)).toEqual({ ok: false, reason });
  }
  expect(youtubePreviewResult({ pluginId: "", items: [], error: "" }, id)).toEqual({ ok: false, reason: "plugin" });
});

test("legacy, ambiguous and failed previews cannot produce download choices", () => {
  for (const data of [null, {}, { ...manifest, error: "unavailable" }, { ...manifest, pluginId: "other@plugin" },
    { ...manifest, items: [...manifest.items, ...manifest.items] },
    ...[[], [video, video], [{ ...video, id: "preview" }], [{ ...video, id: "001" }], [null]].map(variants => ({ ...manifest, items: [{ id, variants }] }))]) {
    expect(parseYoutubePreview(data, id)).toBeNull();
  }
});
