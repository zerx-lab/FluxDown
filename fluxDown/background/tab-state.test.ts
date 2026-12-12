import { describe, expect, mock, test } from "bun:test";
import { compileBundled } from "@/rules/engine";
import { checkElement } from "@/page/dom-scan";
import { HLS_MIME, normalizeHlsPlaylist, parseHlsResponse } from "@/utils/hls-playlist";
import { buildMediaCandidates } from "@/utils/media-candidates";
import type { ElementState } from "./protocol";

// storage.session 缺省：不持久化；tab-state 只在 installTabState 里注册浏览器监听（本测试不调用）。
mock.module("wxt/browser", () => ({ browser: { storage: {}, tabs: {} } }));
const engine = compileBundled();
mock.module("./rules-store", () => ({ getEngine: () => engine }));
// 必须先 mock 再加载被测模块（与 settings.test.ts 同一约定），故此处动态导入。
const {
  getElements,
  addHlsPlaylist,
  getHlsPlaylists,
  getResources,
  getRetiredElements,
  getTabVersion,
  ingestResources,
  isCurrentFramePage,
  registerSession,
  setSessionHooks,
  syncTabPageUrl,
  unseenEvidence,
  updateElements,
} = await import("./tab-state");

let nextTab = 1;

function el(key: string, overrides: Partial<ElementState> = {}): Omit<ElementState, "frameId"> {
  return {
    key,
    tag: "video",
    playing: false,
    visibleRatio: 1,
    rect: { w: 800, h: 450 },
    videoWidth: 0,
    videoHeight: 0,
    currentSrc: "",
    lastPlayedAt: 0,
    lastInteractionAt: 0,
    bindings: [],
    title: "",
    encrypted: false,
    tracks: [],
    ...overrides,
  };
}

const mse = (msId: number, url: string, hid = "h1") => ({
  msId,
  hid,
  bindings: [{ sbId: msId, mime: "video/mp4", kind: "video" as const, exact: [url], temporal: [] }],
});

describe("元素播放会话归档", () => {
  test("复用元素换了 MediaSource：上一会话归档，标题取它播放时的标题而不是换片后的 DOM 文案", () => {
    const tab = nextTab++;
    registerSession(tab, 0, "s");
    updateElements(tab, 0, "s", [el("s:1", { ...mse(1, "https://cdn/a"), playing: true, title: "第7集" })], [], false);
    // 换片前 DOM 已经切到下一条的描述，随后才换上新的 MediaSource
    updateElements(tab, 0, "s", [el("s:1", { ...mse(1, "https://cdn/a"), title: "第8集" })], [], false);
    updateElements(tab, 0, "s", [el("s:1", { ...mse(2, "https://cdn/b"), playing: true, title: "第8集" })], [], false);
    const retired = getRetiredElements(tab);
    expect(retired.map((r) => [r.title, r.bindings[0].exact[0], r.playing])).toEqual([["第7集", "https://cdn/a", false]]);
    expect(retired[0].key).not.toBe("s:1");
    expect(getElements(tab).map((e) => e.msId)).toEqual([2]);
  });

  test("会话又回到元素上（重注入后重新上报同一会话）：不保留重复的历史项", () => {
    const tab = nextTab++;
    registerSession(tab, 0, "old");
    updateElements(tab, 0, "old", [el("old:1", mse(1, "https://cdn/a"))], [], false);
    registerSession(tab, 0, "new");
    expect(getRetiredElements(tab)).toHaveLength(1);
    updateElements(tab, 0, "new", [el("new:1", mse(1, "https://cdn/a"))], [], true);
    expect(getRetiredElements(tab)).toHaveLength(0);
    expect(getElements(tab).map((e) => e.key)).toEqual(["new:1"]);
  });

  test("没有来源证据的元素被移除时不归档", () => {
    const tab = nextTab++;
    updateElements(tab, 0, "s", [el("s:1")], [], false);
    updateElements(tab, 0, "s", [], ["s:1"], false);
    expect(getRetiredElements(tab)).toHaveLength(0);
    expect(getElements(tab)).toHaveLength(0);
  });

  test("帧换了文档（钩子 hid 变化）：上一文档的 MSE 历史会话丢弃；hid 不变（仅重注入）则保留", () => {
    const tab = nextTab++;
    registerSession(tab, 0, "a");
    updateElements(tab, 0, "a", [el("a:1", mse(1, "https://cdn/a", "h1"))], [], false);
    registerSession(tab, 0, "b");
    setSessionHooks(tab, 0, "b", { protocol: 1, hid: "h1", late: false });
    expect(getRetiredElements(tab)).toHaveLength(1);
    registerSession(tab, 0, "c");
    setSessionHooks(tab, 0, "c", { protocol: 1, hid: "h2", late: false });
    expect(getRetiredElements(tab)).toHaveLength(0);
  });
});

describe("sensor 会话登记", () => {
  test("不认识的 sid 发来增量：要求全量重发；全量本身不再要求", () => {
    const tab = nextTab++;
    expect(updateElements(tab, 0, "s", [el("s:1")], [], false)).toBe(true);
    expect(updateElements(tab, 0, "s", [el("s:1")], [], false)).toBe(false);
    const other = nextTab++;
    expect(updateElements(other, 0, "s", [el("s:1")], [], true)).toBe(false);
  });

  test("同帧出现新 sid：旧实例的元素被移除（它们不会再更新），其它帧不受影响", () => {
    const tab = nextTab++;
    updateElements(tab, 0, "old", [el("old:1"), el("old:2")], [], false);
    updateElements(tab, 3, "sub", [el("sub:1")], [], false);
    registerSession(tab, 0, "new");
    expect(getElements(tab).map((e) => e.key)).toEqual(["sub:1"]);
  });

  test("全量快照删掉本 sid 中缺席的元素，其它帧不受影响", () => {
    const tab = nextTab++;
    updateElements(tab, 0, "s", [el("s:1"), el("s:2")], [], false);
    updateElements(tab, 2, "t", [el("t:1")], [], false);
    updateElements(tab, 0, "s", [el("s:2")], [], true);
    expect(getElements(tab).map((e) => e.key).sort()).toEqual(["s:2", "t:1"]);
  });
});

describe("按元素证据补报资源", () => {
  test("只补资源表里没有的 http(s) 地址，按 SourceBuffer 的 MIME 给类型线索；同一地址只检查一次", () => {
    const tab = nextTab++;
    const elements = [
      el("s:1", {
        bindings: [
          { sbId: 1, mime: 'audio/mp4; codecs="mp4a.40.2"', kind: "audio", exact: ["https://cdn/x/a.mp4", "blob:https://p/1"], temporal: [] },
        ],
      }),
    ];
    updateElements(tab, 0, "s", elements, [], false);
    const missing = unseenEvidence(tab, elements);
    expect(missing.map((m) => [m.url, m.mimeType, m.detectedBy])).toEqual([["https://cdn/x/a.mp4", "audio/mp4", "fetch-intercept"]]);
    expect(unseenEvidence(tab, elements)).toEqual([]);
  });
});

describe("无后缀 HLS 资源合并", () => {
  const page = "https://site.example/watch";
  const url = "https://cdn.example/encfile?sign=a%2Fb&cb=1&arg=a%20b";
  const mimeType = "application/octet-stream";
  const generic = {
    url, type: engine.classify(url, mimeType), mimeType, detectedBy: "fetch-intercept", size: 20487,
  } as const;
  const body = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nseg.ts\n#EXT-X-ENDLIST\n";
  const playlist = normalizeHlsPlaylist(parseHlsResponse(body, url, mimeType))!;

  test("清单正文单独到达或与通用响应以任一顺序到达，最终只有一个可下载的原始签名地址", () => {
    expect(generic.type).toBe("other");
    expect(engine.dedupeKey(url, page)).not.toBe(url);
    for (const size of [20487, 65536, -1]) {
      for (const order of ["body-first", "headers-first", "body-only"]) {
        const tab = nextTab++;
        const headers = () => ingestResources(tab, page, [{ ...generic, size }], { frameId: 7 });
        if (order === "headers-first") expect(headers()).toBe(size === 20487 ? 0 : 1);
        const version = getTabVersion(tab);
        addHlsPlaylist(tab, url, playlist, page, "fetch", { frameId: 7 });
        expect(getTabVersion(tab)).toBe(version + 1);
        if (order === "body-first") expect(headers()).toBe(0);
        const resources = getResources(tab);
        expect(resources).toHaveLength(1);
        expect(resources[0]).toMatchObject({ url, type: "stream", mimeType: HLS_MIME, confidence: "high", frameId: 7 });
        const candidates = buildMediaCandidates(resources, {
          fallbackTitle: "Video", hlsPlaylists: getHlsPlaylists(tab), key: (u) => engine.dedupeKey(u, page),
        });
        expect(candidates).toHaveLength(1);
        expect(candidates[0]).toMatchObject({ source: "hls", downloadable: true });
        expect(candidates[0].variants[0]).toMatchObject({ videoUrl: url, mimeType: HLS_MIME });
        expect(candidates[0].variants[0].fileSize).toBeUndefined();
      }
    }
  });

  test("重新观察已入库的通用响应时保留请求凭据、来源和大小，重复上报不新增资源", () => {
    const tab = nextTab++;
    const auth = { cookies: "session=test", headers: { Authorization: "test" }, frameId: 3 };
    ingestResources(tab, page, [{ ...generic, size: 65536, detectedBy: "webRequest" }], { frameId: 3, auth });
    addHlsPlaylist(tab, url, playlist, page, "xhr", { frameId: 3 });
    addHlsPlaylist(tab, url, playlist, page, "xhr", { frameId: 3 });
    expect(getResources(tab)).toMatchObject([{
      ...auth, url, type: "stream", mimeType: HLS_MIME, size: 65536, detectedBy: "webRequest",
    }]);
  });

  test("清单与资源遵循同一忽略规则，换站后不沿用之前的正文", () => {
    const tab = nextTab++;
    syncTabPageUrl(tab, page, "document");
    addHlsPlaylist(tab, "https://pixel.facebook.com/encfile", playlist, page, "fetch", { frameId: 0 });
    expect(getResources(tab)).toHaveLength(0);
    expect(getHlsPlaylists(tab)).toHaveLength(0);
    addHlsPlaylist(tab, url, playlist, page, "xhr", { frameId: 0 });
    expect(getResources(tab)[0].detectedBy).toBe("xhr-intercept");
    const next = "https://other.example/watch";
    syncTabPageUrl(tab, next, "document");
    ingestResources(tab, next, [{ ...generic, type: "video", mimeType: "video/mp4" }]);
    expect(getResources(tab)[0].mimeType).toBe("video/mp4");
  });

  test("名称像清单的分片受配额限制，不能挤掉主列表或作为预取清单跨页", () => {
    const tab = nextTab++;
    syncTabPageUrl(tab, page, "document");
    const paths = Array.from({ length: 520 }, (_, i) => `playlist/seg-${i}.mp4`);
    const text = ["#EXTM3U", ...paths.map((p) => `#EXTINF:4,\n${p}`), "#EXT-X-ENDLIST"].join("\n");
    const video = (path: string) => ({
      ...generic, url: new URL(path, url).href, type: "video", mimeType: "video/mp4", size: 2_000_000,
    } as const);
    addHlsPlaylist(tab, url, parseHlsResponse(text, url, mimeType)!, page);
    ingestResources(tab, page, [video("trailer.mp4"), ...paths.map(video)]);
    expect(getResources(tab)).toHaveLength(152);
    expect(getResources(tab).map((r) => r.url)).toEqual(expect.arrayContaining([url, video("trailer.mp4").url]));
    syncTabPageUrl(tab, page + "/next", "push");
    expect(getResources(tab).map((r) => r.url)).toEqual([url]);
  });

  test("普通歌单附件的文件列表不能触发分片淘汰", () => {
    const tab = nextTab++;
    const paths = Array.from({ length: 160 }, (_, i) => `movie-${i}.mp4`);
    const text = ["#EXTM3U", ...paths.map((p) => `#EXTINF:240,Movie\n${p}`)].join("\n");
    ingestResources(tab, page, [
      { ...generic, type: "stream", mimeType: HLS_MIME, isAttachment: true, filename: "movies.m3u" },
      ...paths.map((path) => ({
        ...generic, url: new URL(path, url).href, type: "video" as const, mimeType: "video/mp4", size: 2_000_000,
      })),
    ]);
    addHlsPlaylist(tab, url, parseHlsResponse(text, url, HLS_MIME)!, page);
    expect(getResources(tab)).toHaveLength(161);
  });

  test("长清单晚于分片到达时立即执行分片配额，直播窗口前进后仍保留已播地址", () => {
    const tab = nextTab++;
    const paths = Array.from({ length: 4450 }, (_, i) => `seg-${i}.mp4`);
    const text = ["#EXTM3U", "#EXT-X-TARGETDURATION:4", ...paths.map((p) => `#EXTINF:4,\n${p}`)].join("\n");
    const playlist = normalizeHlsPlaylist(parseHlsResponse(text, url, mimeType))!;
    const video = (path: string) => ({
      ...generic, url: new URL(path, url).href, type: "video", mimeType: "video/mp4", size: 2_000_000,
    } as const);
    ingestResources(tab, page, ["trailer.mp4", ...paths.slice(-160)].map(video));
    addHlsPlaylist(tab, url, playlist, page);
    expect(getResources(tab)).toHaveLength(152);
    addHlsPlaylist(tab, url, parseHlsResponse(body, url, mimeType)!, page);
    const candidates = buildMediaCandidates(getResources(tab), {
      fallbackTitle: "Video", pageUrl: page, hlsPlaylists: getHlsPlaylists(tab), key: engine.dedupeKey,
    });
    expect(candidates.find((c) => c.source === "hls")?.fragmentCount).toBe(150);
    expect(candidates.filter((c) => c.source === "direct").map((c) => c.variants[0].videoUrl))
      .toEqual([video("trailer.mp4").url]);
  });

  const nextPage = page + "/next";
  const mp4 = { url, type: "video", mimeType: "video/mp4", size: 8_200_000, detectedBy: "webRequest" } as const;
  function prefetchedTab(withBody = true) {
    const tab = nextTab++;
    syncTabPageUrl(tab, page, "document");
    ingestResources(tab, page, [{
      url, type: "stream", mimeType: HLS_MIME, detectedBy: "webRequest", size: 123, filename: "old.m3u8",
    }], { frameId: 0, auth: { cookies: "old" }, ruleIds: ["old"] });
    if (withBody) addHlsPlaylist(tab, url, playlist, page);
    syncTabPageUrl(tab, nextPage, "push");
    return tab;
  }

  function candidatesFor(tab: number) {
    return buildMediaCandidates(getResources(tab), {
      fallbackTitle: "Video", pageUrl: nextPage, key: engine.dedupeKey, hlsPlaylists: getHlsPlaylists(tab),
    });
  }

  test("同站换页后复用清单地址的媒体沿用新响应，旧正文、大小、文件名和凭据一起失效", () => {
    for (const withBody of [true, false]) {
      for (const detectedBy of ["webRequest", "fetch-intercept", "xhr-intercept"] as const) {
        const tab = prefetchedTab(withBody);
        const current = { ...mp4, detectedBy, url: detectedBy === "xhr-intercept" ? url.replace("cb=1", "cb=2") : url };
        expect(ingestResources(tab, nextPage, [current], { ruleIds: ["new"] })).toBe(0);
        const [resource] = getResources(tab);
        expect(resource).toMatchObject({ ...current, pageUrl: nextPage, ruleIds: ["new"] });
        expect(resource.cookies).toBeUndefined();
        expect(resource.filename).not.toBe("old.m3u8");
        expect(getHlsPlaylists(tab)).toHaveLength(0);
        expect(candidatesFor(tab)).toMatchObject([{
          source: "direct", variants: [{ videoUrl: current.url, fileSize: mp4.size, mimeType: mp4.mimeType }],
        }]);
      }
    }
  });

  test("DOM、API 和通用响应不能确认预取清单，也不阻止迟到的实际视频响应纠正类型", () => {
    const tab = prefetchedTab();
    ingestResources(tab, nextPage, [
      { ...mp4, detectedBy: "dom-scan", elementKey: "player" }, { ...mp4, detectedBy: "api-scan" }, generic,
    ]);
    expect(getResources(tab)[0]).toMatchObject({ elementKey: "player", carried: true });
    expect(candidatesFor(tab)).toMatchObject([{ source: "hls", provisional: true }]);
    ingestResources(tab, nextPage, [mp4]);
    expect(candidatesFor(tab)).toMatchObject([{ source: "direct" }]);
    const unused = prefetchedTab();
    ingestResources(unused, nextPage, [generic]);
    syncTabPageUrl(unused, page, "pop");
    expect(getResources(unused)).toHaveLength(0);
    expect(getHlsPlaylists(unused)).toHaveLength(0);
  });

  test("自动连播只请求分片仍可下载预取的完整视频，本页确认清单后不被重复响应降级", () => {
    const tab = prefetchedTab();
    ingestResources(tab, nextPage, [{ ...mp4, url: "https://cdn.example/seg.ts", mimeType: "video/mp2t" }]);
    expect(candidatesFor(tab)).toMatchObject([{ source: "hls", provisional: true, downloadable: true, fragmentCount: 1 }]);
    addHlsPlaylist(tab, url, playlist, nextPage);
    ingestResources(tab, nextPage, [mp4, generic]);
    const [candidate] = candidatesFor(tab);
    expect(candidate.source).toBe("hls");
    expect(candidate.provisional).toBeUndefined();
    expect(candidate.fragmentCount).toBe(1);
  });

  test("换页后的 fMP4 由当前清单认领，正文晚于视频响应也能重新确认 HLS", () => {
    const tab = prefetchedTab();
    const master = "https://cdn.example/current.m3u8";
    addHlsPlaylist(tab, master, { children: [], segmentDirs: [], segmentUrls: [url] }, nextPage);
    ingestResources(tab, nextPage, [mp4]);
    expect(candidatesFor(tab)).toMatchObject([{ source: "hls", fragmentCount: 1, variants: [{ videoUrl: master }] }]);
    const second = prefetchedTab();
    ingestResources(second, nextPage, [mp4]);
    addHlsPlaylist(second, url, playlist, nextPage);
    expect(candidatesFor(second)).toMatchObject([{ source: "hls", downloadable: true }]);
  });

  test("上一页主列表不能继续认领已变为 MP4 的子列表，其他预取画质仍可用", () => {
    const tab = nextTab++;
    const master = "https://cdn.example/master.m3u8";
    const hd = "https://cdn.example/hd";
    const sd = "https://cdn.example/sd";
    const children = [url, hd, sd];
    syncTabPageUrl(tab, page, "document");
    addHlsPlaylist(tab, master, {
      children, segmentDirs: [], variants: children.map((url, i) => ({ url, height: [1080, 720, 480][i] })),
    }, page);
    addHlsPlaylist(tab, url, playlist, page);
    syncTabPageUrl(tab, nextPage, "push");
    ingestResources(tab, nextPage, [mp4]);
    const candidates = candidatesFor(tab);
    const hls = candidates.find((c) => c.source === "hls")!;
    expect(hls.variants.map((v) => v.videoUrl)).toEqual([master, hd, sd]);
    expect(hls.rawResourceIds).not.toContain(engine.dedupeKey(url, nextPage));
    expect(candidates.find((c) => c.source === "direct")?.variants[0].fileSize).toBe(mp4.size);
    addHlsPlaylist(tab, url, playlist, nextPage);
    expect(candidatesFor(tab)[0].variants.map((v) => v.videoUrl)).toEqual([master, url, hd, sd]);
  });

  test("预取资源被淘汰时同步释放清单，后续同址响应不会被孤立正文重新标记", () => {
    const tab = prefetchedTab();
    ingestResources(tab, nextPage, Array.from({ length: 500 }, (_, i) => ({
      ...mp4, url: `https://cdn.example/video-${i}.mp4`,
    })));
    expect(getResources(tab).some((r) => r.url === url)).toBe(false);
    expect(getHlsPlaylists(tab)).toHaveLength(0);
    ingestResources(tab, nextPage, [mp4]);
    expect(getResources(tab).find((r) => r.url === url)).toMatchObject(mp4);
  });

  test("直播滑窗保留已观察的 fMP4，未请求的旧地址释放，分片不能挤掉主列表与独立视频", () => {
    const tab = nextTab++;
    syncTabPageUrl(tab, page, "document");
    const base = "https://cdn.example/";
    const video = (name: string) => ({ ...generic, url: base + name, type: "video", mimeType: "video/mp4", size: 2_000_000 } as const);
    ingestResources(tab, page, [generic, video("movie.mp4"), { ...video("archive.ts"), isAttachment: true }]);
    for (let i = 0; i < 160; i++) {
      const segment = video(`${i}.mp4`);
      addHlsPlaylist(tab, url, {
        children: [], segmentDirs: [base], segmentUrls: [segment.url, base + `unused-${i}.mp4`],
      }, page);
      ingestResources(tab, page, [segment]);
    }
    const urls = getResources(tab).map((r) => r.url);
    expect(urls).toHaveLength(153);
    expect(urls).toContain(base + "archive.ts");
    expect(urls).toContain(url);
    expect(urls).toContain(base + "movie.mp4");
    const hlsPlaylists = getHlsPlaylists(tab);
    const candidates = buildMediaCandidates(getResources(tab), {
      fallbackTitle: "Video", pageUrl: page, hlsPlaylists, key: engine.dedupeKey,
    });
    expect(candidates.find((c) => c.source === "hls")?.fragmentCount).toBe(150);
    expect(candidates.filter((c) => c.source === "direct").map((c) => c.variants[0].videoUrl).sort())
      .toEqual([base + "archive.ts", base + "movie.mp4"]);
    const referenced = hlsPlaylists[0].playlist.segmentUrls!;
    expect(referenced).not.toContain(base + "unused-0.mp4");
    expect(referenced).not.toContain(base + "movie.mp4");
    expect(referenced).toEqual(expect.arrayContaining(urls.filter((u) => /\/\d+\.mp4$/.test(u))));
  });

  test("后到的清单类型可以纠正早期视频猜测，重复上报不能降级", () => {
    const tab = nextTab++;
    ingestResources(tab, page, [
      { ...generic, type: "video", mimeType: "video/mp4" },
      { ...generic, mimeType: "Audio/X-MpegURL; charset=UTF-8", detectedBy: "xhr-intercept" },
      generic,
    ]);
    expect(getResources(tab)).toMatchObject([{
      url, type: "stream", mimeType: "application/vnd.apple.mpegurl", confidence: "high",
    }]);
  });
});

describe("嵌入 PDF 入库", () => {
  const scanCtx = { classify: (url: string) => engine.classify(url), sniffImages: false, keyOf: () => undefined };

  test("<embed type=application/pdf> 指向无扩展名地址：按作者声明的 MIME 归为文档，默认视图可见", () => {
    const tab = nextTab++;
    const embed = { tagName: "EMBED", src: "https://x.com/preview/42", type: "Application/PDF" } as unknown as Element;
    ingestResources(tab, "https://x.com/doc", checkElement(embed, "dom-scan", scanCtx));
    expect(getResources(tab).map((r) => [r.url, r.type, r.mimeType, r.confidence])).toEqual([
      ["https://x.com/preview/42", "document", "application/pdf", "medium"],
    ]);
  });

  test("<object> 未声明 type 时只靠地址分类，不臆造 MIME", () => {
    const tab = nextTab++;
    const object = { tagName: "OBJECT", data: "https://x.com/preview/43", type: "" } as unknown as Element;
    expect(checkElement(object, "dom-scan", scanCtx)).toEqual([
      { url: "https://x.com/preview/43", type: "other", detectedBy: "dom-scan" },
    ]);
    ingestResources(tab, "https://x.com/doc", checkElement(object, "dom-scan", scanCtx));
    expect(getResources(tab).map((r) => [r.type, r.confidence])).toEqual([["other", "low"]]);
  });

  test("接口路径下的 PDF 响应入库复核时不被路径噪音规则丢弃；同路径无 MIME 的请求仍被丢弃", () => {
    const tab = nextTab++;
    ingestResources(tab, "https://x.com/doc", [
      {
        url: "https://x.com/api/v1/files/42/content",
        type: "document",
        mimeType: "application/pdf",
        size: 5 * 1024 * 1024,
        detectedBy: "webRequest",
      },
      { url: "https://x.com/api/v1/files/42/meta", type: "other", detectedBy: "dom-scan" },
    ]);
    expect(getResources(tab).map((r) => [r.url, r.type, r.confidence])).toEqual([
      ["https://x.com/api/v1/files/42/content", "document", "high"],
    ]);
  });
});

describe("帧上报的页面归属", () => {
  test("顶层帧按当前投影判定，子帧（嵌入播放器）的 location 不是 tab 页面也接受", () => {
    const tab = nextTab++;
    syncTabPageUrl(tab, "https://site.example/watch/1.html", "document");
    expect(isCurrentFramePage(tab, 0, "https://site.example/watch/1.html")).toBe(true);
    expect(isCurrentFramePage(tab, 0, "https://site.example/watch/0.html")).toBe(false);
    expect(isCurrentFramePage(tab, 82, "https://player.example/embed/abc#site.example")).toBe(true);
  });
});
