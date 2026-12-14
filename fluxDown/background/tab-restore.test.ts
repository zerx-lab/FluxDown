import { describe, expect, test } from "bun:test";
import type { DashManifest } from "@/utils/dash-manifest";
import type { DetectedResource } from "@/utils/resource-types";
import type { ElementState } from "./protocol";
import { hlsSegmentKeys } from "@/utils/hls-ownership";
import { mergeRestoredTab } from "./tab-restore";
import type { PersistedTab, RestorableState } from "./tab-restore";

const PAGE = "https://example.com/watch?v=1";

function resource(id: string): DetectedResource {
  return { id, url: `https://cdn.example.com/${id}.mp4` } as DetectedResource;
}

function element(key: string, frameId = 0): ElementState {
  return { key, frameId } as ElementState;
}

function emptyState(pageUrl = ""): RestorableState {
  return {
    pageUrl,
    resources: new Map(),
    manifests: new Map(),
    carriedManifests: new Set(),
    hlsPlaylists: new Map(),
    elements: new Map(),
    sessions: new Map(),
    retired: [],
  };
}

const saved: PersistedTab = {
  pageUrl: PAGE,
  resources: [resource("r1"), resource("r2")],
  manifests: [{ url: "https://cdn.example.com/a.mpd", manifest: { id: "m" } as unknown as DashManifest }],
  elements: [element("e1")],
};

const identity = (raw: unknown) => raw as DashManifest;

describe("mergeRestoredTab", () => {
  test("SW 被消息唤醒后已有空状态：快照仍被恢复（修复前整体跳过）", () => {
    const state = emptyState(); // stateOf() 先建出的空状态
    expect(mergeRestoredTab(state, saved, PAGE, identity)).toBe(true);
    expect([...state.resources.keys()]).toEqual(["r1", "r2"]);
    expect(state.manifests.size).toBe(1);
    expect([...state.elements.keys()]).toEqual(["e1"]);
    expect(state.pageUrl).toBe(PAGE);
  });

  test("同页恢复兼容目录快照和压缩分片，不能把同目录视频补成分片", () => {
    const state = emptyState();
    const dir = "https://cdn.example.com/";
    const old = { children: [], segmentDirs: [dir] };
    const compact = { ...old, segmentGroups: [{ dir, files: ["tail.mp4"] }] };
    const hlsPlaylists = [
      { url: dir + "old.m3u8", playlist: old },
      { url: dir + "new.m3u8", playlist: compact },
    ];
    expect(mergeRestoredTab(state, { ...saved, hlsPlaylists }, PAGE, identity)).toBe(true);
    expect(state.hlsPlaylists.get(dir + "old.m3u8")).toEqual(old);
    const keys = hlsSegmentKeys(state.hlsPlaylists.get(dir + "new.m3u8")!, (url) => url, PAGE);
    expect(keys.has(dir + "tail.mp4")).toBe(true);
    expect(keys.has(dir + "r1.mp4")).toBe(false);
  });

  test("实时数据优先，只补快照里有而实时没有的项", () => {
    const live = { ...resource("r1"), url: "https://live.example.com/r1.mp4" } as DetectedResource;
    const state = emptyState(PAGE);
    state.resources.set("r1", live);
    state.elements.set("e2", element("e2"));
    expect(mergeRestoredTab(state, saved, PAGE, identity)).toBe(true);
    expect(state.resources.get("r1")).toBe(live);
    expect(state.resources.has("r2")).toBe(true);
    expect([...state.elements.keys()].sort()).toEqual(["e1", "e2"]);
  });

  test("恢复预取清单时尊重先到的实时媒体，弱线索不会把预取升级为本页清单", () => {
    const id = "https://cdn.example/encfile";
    const prior = { ...resource(id), url: id, carried: true, type: "stream", mimeType: "application/vnd.apple.mpegurl" } as const;
    const snapshot: PersistedTab = {
      ...saved, resources: [prior], hlsPlaylists: [{ url: id, playlist: { children: [], segmentDirs: ["https://cdn.example/"] } }],
    };
    for (const detectedBy of ["webRequest", "dom-scan"] as const) {
      const state = emptyState(PAGE);
      const live = { ...resource(id), url: id, type: "video", mimeType: "video/mp4", detectedBy } as const;
      state.resources.set(id, live);
      expect(mergeRestoredTab(state, snapshot, PAGE, identity)).toBe(true);
      if (detectedBy === "webRequest") {
        expect(state.resources.get(id)).toBe(live);
        expect(state.hlsPlaylists.has(id)).toBe(false);
      } else {
        expect(state.resources.get(id)?.carried).toBe(true);
        expect(state.hlsPlaylists.has(id)).toBe(true);
      }
    }
  });

  test("old captures with stripped cookies are unknown, not fresh requests", () => {
    const state = emptyState();
    const snapshot: PersistedTab = {
      ...saved,
      resources: [
        { ...resource("previous"), detectedBy: "webRequest", contextUnknown: false },
        { ...resource("older"), detectedBy: "webRequest" },
        { ...resource("unrequested"), detectedBy: "api-scan" },
      ],
    };
    mergeRestoredTab(state, snapshot, PAGE, identity);
    expect(state.resources.get("previous")?.contextUnknown).toBe(true);
    expect(state.resources.get("older")?.contextUnknown).toBe(true);
    expect(state.resources.get("unrequested")?.contextUnknown).toBeUndefined();
  });

  test("快照属于另一个页面：丢弃，不污染当前页", () => {
    const state = emptyState("https://example.com/other");
    expect(mergeRestoredTab(state, saved, undefined, identity)).toBe(false);
    expect(state.resources.size).toBe(0);
    // 实时 URL 未知时，以 tab 当前 URL 判断
    const unknown = emptyState();
    expect(mergeRestoredTab(unknown, saved, "https://example.com/other", identity)).toBe(false);
    expect(unknown.resources.size).toBe(0);
  });

  test("hash 变化不算换页", () => {
    const state = emptyState();
    expect(mergeRestoredTab(state, saved, `${PAGE}#t=30`, identity)).toBe(true);
    expect(state.resources.size).toBe(2);
  });

  test("帧已登记了新的 sensor 会话：快照里旧会话的元素不再恢复（它们不会再更新或被移除）", () => {
    const state = emptyState(PAGE);
    state.sessions.set(0, { sid: "new", hooks: null });
    const snapshot: PersistedTab = {
      ...saved,
      elements: [element("old:1"), element("new:1"), element("sub:1", 3)],
      sessions: [{ frameId: 0, sid: "old", hooks: null }, { frameId: 3, sid: "sub", hooks: null }],
    };
    expect(mergeRestoredTab(state, snapshot, PAGE, identity)).toBe(true);
    expect([...state.elements.keys()].sort()).toEqual(["new:1", "sub:1"]);
    expect(state.sessions.get(0)?.sid).toBe("new");
    expect(state.sessions.get(3)?.sid).toBe("sub");
  });
});
