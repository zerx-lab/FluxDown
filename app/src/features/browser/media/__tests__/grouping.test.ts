// 资源归类：同一个视频合成一项，广告片段与短音效进「其他」，换页清空，数量有上限。
import { describe, expect, test } from "nsh/test";
import type { PageResource } from "../../component";
import { arrange, type MediaItem } from "../grouping";
import { createNameCache, linkOf, namesOf } from "../labels";
import { bindResources, chooseSource, chosenSource, clearPicked, forgetTab, MAX_RESOURCES, mediaOf, pick, resourceCount } from "../resources";
import { MB, receiveResources, resource, unexpectedGap } from "./samples";

let tabs = 0;
/** 每个用例用自己的标签页，互不影响。 */
const newTab = (): string => `tab-${(tabs += 1)}`;

function load(...added: Partial<PageResource>[]): { tab: string; items: readonly MediaItem[] } {
  const tab = newTab();
  receiveResources(tab, { reset: true, added: added.map(resource) });
  return { tab, items: mediaOf(tab).items };
}

const urlsOf = (item: MediaItem | undefined): string[] => (item?.sources ?? []).map((source) => source.resource.url);

describe("同一个视频合成一项", () => {
  test("文件名里只有画质不同：合成一项，画质高的在前", () => {
    const { items } = load(
      { url: "https://v1.example.com/movie/trailer_480p.mp4", size: 40 * MB },
      { url: "https://v2.example.com/movie/trailer_1080p.mp4", size: 200 * MB },
      { url: "https://v1.example.com/movie/trailer_720p.mp4", size: 90 * MB },
    );
    expect(items.length).toBe(1);
    expect(items[0]?.sources.map(({ lines }) => lines)).toEqual([1080, 720, 480]);
  });

  test("目录里写画质、播放清单与整个文件：都是同一个视频", () => {
    const { items } = load(
      { url: "https://cdn.example.com/films/aurora/master.m3u8", kind: "hls" },
      { url: "https://cdn.example.com/films/aurora/720p/index.m3u8", kind: "hls" },
      { url: "https://cdn.example.com/films/aurora/manifest.mpd", kind: "dash" },
      { url: "https://cdn.example.com/films/aurora_1080p.mp4", size: 300 * MB },
    );
    expect(items.length).toBe(1);
    expect(items[0]?.sources.length).toBe(4);
  });

  test("签名和时间不同的同一个地址是一项；参数指明内容时是几项", () => {
    const signed = load(
      { url: "https://cdn.example.com/a/lecture-one.mp4?token=1&expires=9", size: 80 * MB },
      { url: "https://cdn.example.com/a/lecture-one.mp4?token=2&expires=10", size: 80 * MB },
    );
    expect(signed.items.length).toBe(1);
    const played = load(
      { url: "https://cdn.example.com/play?id=11&quality=720", size: 80 * MB },
      { url: "https://cdn.example.com/play?id=11&quality=1080", size: 160 * MB },
      { url: "https://cdn.example.com/play?id=12&quality=720", size: 80 * MB },
    );
    expect(played.items.length).toBe(2);
  });

  test("同一种画质换了签名或服务器又来一次：不重复列出，留资料全的、最新的", () => {
    const [clip] = load(
      { url: "https://v1.example.com/f/story_720p.mp4?token=1&t=10", size: 90 * MB },
      { url: "https://v1.example.com/f/story_720p.mp4?token=2&t=20" },
      { url: "https://v2.example.com/f/story_720p.mp4?token=3&t=30", size: 90 * MB },
      { url: "https://v1.example.com/f/story_1080p.mp4?token=4&t=40", size: 190 * MB },
    ).items;
    expect(urlsOf(clip)).toEqual([
      "https://v1.example.com/f/story_1080p.mp4?token=4&t=40",
      "https://v2.example.com/f/story_720p.mp4?token=3&t=30",
    ]);
  });

  test("播放接口靠参数区分内容：单独的编号或令牌不当作签名", () => {
    const { items } = load(
      { url: "https://play.example.com/watch.php?t=11" },
      { url: "https://play.example.com/watch.php?t=12" },
      { url: "https://play.example.com/stream?token=abc" },
      { url: "https://play.example.com/stream?token=def" },
    );
    expect(items.length).toBe(4);
  });

  test("播放器分段取的地址：换成整个文件，不把一段的大小当成文件大小", () => {
    const { tab, items } = load({
      url: "https://video.example.com/v/10000_2839_n.mp4?oh=ab&bytestart=0&byteend=859",
      name: "10000_2839_n.mp4",
      size: 860,
    });
    expect(urlsOf(items[0])).toEqual(["https://video.example.com/v/10000_2839_n.mp4?oh=ab"]);
    expect(items[0]?.sources[0]?.resource.size).toBe(null);
    expect(resourceCount(tab)).toBe(1);
  });

  test("只有令牌不同、大小也不同：是两个视频；大小后来才知道时，勾选不会换到另一个上", () => {
    const at = (token: string) => `https://api.example.com/play/video.mp4?token=${token}`;
    const { tab, items } = load({ id: "a", url: at("a") }, { id: "b", url: at("b"), size: 90 * MB }, { id: "c", url: at("c"), size: 200 * MB });
    expect(items.map(urlsOf)).toEqual([[at("b")], [at("c")]]);
    pick(tab, [items[1]?.key ?? ""], true);
    receiveResources(tab, { reset: false, added: [resource({ id: "a", url: at("a"), size: 200 * MB })] });
    const page = mediaOf(tab);
    const other = page.items.find((item) => urlsOf(item).includes(at("b")));
    expect(page.items.length).toBe(2);
    expect(page.picked.has(other?.key ?? "")).toBe(false);
  });

  test("播放清单报告的是清单自己的大小：不当作视频的大小，也不因此进「其他」", () => {
    const { items } = load(
      { url: "https://cdn.example.com/live/room/master.m3u8", kind: "hls", size: 5_000 },
      { url: "https://cdn.example.com/films/aurora.mp4", size: 900 * MB },
    );
    expect(items.map(({ main }) => main)).toEqual([true, true]);
    expect(items[0]?.sources[0]?.resource.size).toBe(null);
  });

  test("低延迟直播不断更新清单：始终是一项，下载地址不带更新用的序号", () => {
    const at = (part: number) => `https://live.example.com/chunks.m3u8?room=7&_HLS_msn=${part}&_HLS_part=1`;
    const { items } = load(...[1, 2, 3].map((part) => ({ url: at(part), kind: "hls" as const, size: 900 + part })));
    expect(items.map(urlsOf)).toEqual([["https://live.example.com/chunks.m3u8?room=7"]]);
  });

  test("不同目录下的同名清单、时长明显不同的同名文件：不合并", () => {
    const { items } = load(
      { url: "https://cdn.example.com/ep1/index.m3u8", kind: "hls" },
      { url: "https://cdn.example.com/ep2/index.m3u8", kind: "hls" },
      { url: "https://a.example.net/v/scene_720p.mp4", durationMs: 600_000 },
      { url: "https://a.example.net/v/scene_1080p.mp4", durationMs: 90_000 },
    );
    expect(items.length).toBe(4);
  });

  test("有一种画质没有加密就能下载；全部加密的只说明", () => {
    const [mixed] = load(
      { url: "https://cdn.example.com/show/clip_1080p.mp4", protected: true },
      { url: "https://cdn.example.com/show/clip_480p.mp4", size: 60 * MB },
    ).items;
    expect(mixed?.protected).toBe(false);
    expect(urlsOf(mixed)).toEqual(["https://cdn.example.com/show/clip_480p.mp4"]);
    const { tab, items } = load({ url: "https://cdn.example.com/drm/main.mpd", kind: "dash", protected: true });
    expect(items[0]?.protected).toBe(true);
    expect(resourceCount(tab)).toBe(0);
  });
});

describe("主要内容与「其他」", () => {
  test("正片旁边的广告片段、预览与提示音进「其他」", () => {
    const { tab, items } = load(
      { url: "https://cdn.example.com/films/aurora.mp4", size: 900 * MB, durationMs: 5_400_000 },
      { url: "https://ads.example.net/spot-a.mp4", size: 3 * MB, durationMs: 15_000 },
      { url: "https://cdn.example.com/preview/next-film.mp4", size: 2 * MB, durationMs: 8_000 },
      { url: "https://cdn.example.com/ui/notify.mp3", kind: "audio", size: 30_000, durationMs: 1_200 },
    );
    expect(items.filter(({ main }) => main).map(urlsOf)).toEqual([["https://cdn.example.com/films/aurora.mp4"]]);
    expect(resourceCount(tab)).toBe(1);
  });

  test("一页都是短视频：不当作广告", () => {
    const { items } = load(
      { url: "https://cdn.example.com/s/cat-one.mp4", size: 4 * MB, durationMs: 14_000 },
      { url: "https://cdn.example.com/s/dog-two.mp4", size: 5 * MB, durationMs: 22_000 },
    );
    expect(items.every(({ main }) => main)).toBe(true);
  });

  test("面板开着时：已经列出的不换位置也不挪进「其他」，新来的接在后面", () => {
    const tab = newTab();
    const short = resource({ url: "https://cdn.example.com/a/intro-clip.mp4", size: 6 * MB, durationMs: 20_000 });
    receiveResources(tab, { reset: true, added: [short] });
    const before = arrange(mediaOf(tab).items, []);
    const long = resource({ url: "https://cdn.example.com/b/full-film.mp4", size: 900 * MB, durationMs: 5_400_000 });
    receiveResources(tab, { reset: false, added: [long] });
    const shown = before.main.map(({ key }) => key);
    const after = arrange(mediaOf(tab).items, shown);
    expect(after.main.map(({ key }) => key).slice(0, 1)).toEqual(shown);
    expect(after.main.map(urlsOf).at(-1)).toEqual([long.url]);
    // 下次打开重新分：短的那段进「其他」。
    expect(arrange(mediaOf(tab).items, []).other.map(urlsOf)).toEqual([[short.url]]);
  });
});

describe("名称", () => {
  test("文件名说得清就用它；只是编号或清单时用网页标题，多个时加序号", () => {
    const { tab, items } = load(
      { url: "https://cdn.example.com/x/1/index.m3u8", kind: "hls" },
      { url: "https://cdn.example.com/y/8839201.mp4", name: "8839201.mp4", size: 90 * MB },
      { url: "https://cdn.example.com/z/holiday-in-kyoto.mp4", name: "holiday-in-kyoto.mp4", size: 90 * MB },
    );
    const names = namesOf(mediaOf(tab), "京都旅行");
    expect(items.map(({ key }) => names.get(key)?.text)).toEqual(["京都旅行", "京都旅行 2", "holiday-in-kyoto.mp4"]);
    const links = items.map((item) => linkOf(chosenSource(mediaOf(tab), item).resource, names.get(item.key)));
    expect(links.map(({ fileName }) => fileName)).toEqual(["京都旅行", "京都旅行 2", null]);
  });
});

describe("网页组件交接", () => {
  test("跳批撤销确认，迟到的增量和旧全量都不能覆盖恢复后的页面", () => {
    const tab = newTab();
    let requests = 0;
    const binding = bindResources(tab, () => requests++);
    const film = resource({ size: 90 * MB });
    const batch = { documentId: "1", version: "01", previousVersion: null, reset: true, added: [film] };
    binding.receive(batch);
    binding.receive({ ...batch, version: "03", previousVersion: "02", reset: false });
    expect(requests).toBe(1);
    const current = bindResources(tab, () => requests++);
    expect(current.version).toBe(null);
    current.receive({ ...batch, version: "04", added: [] });
    const restored = mediaOf(tab);
    current.receive({ ...batch, version: "02", previousVersion: "01", reset: false });
    current.receive(batch);
    expect(mediaOf(tab)).toBe(restored);
    expect(restored.items.length).toBe(0);
    expect(requests).toBe(1);
    expect(bindResources(tab, unexpectedGap).version).toBe("04");
    forgetTab(tab);
  });

  test("缺少基线或文档不符的增量不能成为可复用的缓存", () => {
    const tab = newTab();
    let requests = 0;
    const delta = { documentId: "1", version: "02", previousVersion: "01", reset: false, added: [resource({})] };
    bindResources(tab, () => requests++).receive(delta);
    expect(requests).toBe(1);
    const current = bindResources(tab, () => requests++);
    expect(current.version).toBe(null);
    expect(mediaOf(tab).items.length).toBe(0);
    current.receive({ ...delta, reset: true, previousVersion: null, version: "03" });
    current.receive({ ...delta, documentId: "2", previousVersion: "03", version: "04" });
    expect(requests).toBe(2);
    expect(bindResources(tab, unexpectedGap).version).toBe(null);
    forgetTab(tab);
  });

  test("只确认已收到的版本，旧组件的事件和解绑不影响接手的组件", () => {
    const tab = newTab();
    const old = bindResources(tab, unexpectedGap);
    expect(old.version).toBe(null);
    const film = resource({ id: "r1", size: 90 * MB });
    const batch = { documentId: "1", version: "1:1", previousVersion: null, reset: true, added: [film] };
    old.receive(batch);
    const item = mediaOf(tab).items[0];
    if (!item) throw new Error("没有影片");
    chooseSource(tab, item.key, item.sources[0]?.rendition ?? "");
    const selected = mediaOf(tab);
    const current = bindResources(tab, unexpectedGap);
    expect(current.version).toBe(batch.version);
    old.receive({ ...batch, version: "1:2", added: [] });
    old.detach();
    expect(mediaOf(tab)).toBe(selected);
    current.receive({ ...batch, version: "1:3", added: [{ ...film, width: 1920 }] });
    expect([...mediaOf(tab).picked]).toEqual([item.key]);
    expect(mediaOf(tab).chosen.get(item.key)).toBe(item.sources[0]?.rendition);
    current.detach();
    const next = bindResources(tab, unexpectedGap);
    expect(next.version).toBe("1:3");
    // 重建的 WebView 可能再次发出相同的 r1 和地址。
    next.receive({ ...batch, documentId: "2", version: "2:1" });
    expect(mediaOf(tab).picked.size).toBe(0);
    expect(mediaOf(tab).chosen.size).toBe(0);
    forgetTab(tab);
    next.receive(batch);
    const fresh = bindResources(tab, unexpectedGap);
    expect(fresh.version).toBe(null);
    expect(mediaOf(tab).items).toEqual([]);
    fresh.detach();
  });

  test("仅勾选复用名称；标题、画质和资源变化都要更新", () => {
    const { tab, items } = load({ kind: "hls", url: "https://a.test/master.m3u8" });
    const names = createNameCache();
    const item = items[0];
    if (!item) throw new Error("没有播放清单");
    const first = names(mediaOf(tab), "春");
    pick(tab, [item.key], true);
    expect(names(mediaOf(tab), "春")).toBe(first);
    const renamed = names(mediaOf(tab), "夏");
    expect(renamed.get(item.key)?.text).toBe("夏");
    chooseSource(tab, item.key, item.sources[0]?.rendition ?? "");
    const chosen = names(mediaOf(tab), "夏");
    expect(chosen === renamed).toBe(false);
    receiveResources(tab, { reset: false, added: [resource({ name: "second.mp4" })] });
    expect(names(mediaOf(tab), "夏").size).toBe(2);
    forgetTab(tab);
  });
});

describe("勾选", () => {
  test("又发现新的画质、大小与资源：勾选与选好的画质都在", () => {
    const { tab, items } = load({ id: "a", url: "https://cdn.example.com/f/story_720p.mp4?sign=1", size: 90 * MB });
    const key = items[0]?.key ?? "";
    chooseSource(tab, key, items[0]?.sources[0]?.rendition ?? "");
    receiveResources(tab, {
      reset: false,
      added: [
        resource({ id: "b", url: "https://cdn.example.com/f/story_1080p.mp4?sign=2", size: 190 * MB, durationMs: 1_200_000 }),
        resource({ id: "c", url: "https://cdn.example.com/g/other-film.mp4", size: 300 * MB }),
        // 签名过期后网页重新请求了同一个文件。
        resource({ id: "d", url: "https://cdn.example.com/f/story_720p.mp4?sign=3", size: 90 * MB, durationMs: 1_200_000 }),
      ],
    });
    const page = mediaOf(tab);
    expect([...page.picked]).toEqual([key]);
    const item = page.items.find((other) => other.key === key);
    expect(item && chosenSource(page, item).resource.url).toBe("https://cdn.example.com/f/story_720p.mp4?sign=3");
    clearPicked(tab);
    expect(mediaOf(tab).picked.size).toBe(0);
  });

  test("换页清空资源与勾选；关闭标签页后不留下", () => {
    const { tab, items } = load({ url: "https://cdn.example.com/f/story.mp4", size: 90 * MB });
    pick(tab, items.map(({ key }) => key), true);
    receiveResources(tab, { reset: true, added: [] });
    expect(mediaOf(tab).items).toEqual([]);
    expect(mediaOf(tab).picked.size).toBe(0);
    receiveResources(tab, { reset: false, added: [resource({ url: "https://cdn.example.com/f/story.mp4", size: 90 * MB })] });
    expect(mediaOf(tab).picked.size).toBe(0);
    // 下一个网页也有同一个视频：没有在那里选过，不能算选中。
    pick(tab, mediaOf(tab).items.map(({ key }) => key), true);
    receiveResources(tab, { reset: true, added: [resource({ url: "https://cdn.example.com/f/story.mp4", size: 90 * MB })] }, `${tab}-next`);
    expect(mediaOf(tab).items.length).toBe(1);
    expect(mediaOf(tab).picked.size).toBe(0);
    forgetTab(tab);
    expect(resourceCount(tab)).toBe(0);
  });

  test("外壳把子清单收回、换成主清单：还是同一项，勾选不丢", () => {
    const film = resource({ id: "film", url: "https://cdn.example.com/g/other-film.mp4", size: 300 * MB });
    const { tab, items } = load({ id: "child", url: "https://cdn.example.com/f/720p/index.m3u8", kind: "hls" }, film);
    pick(tab, [items[0]?.key ?? ""], true);
    const master = resource({ id: "master", url: "https://cdn.example.com/f/master.m3u8", kind: "hls" });
    receiveResources(tab, { reset: true, added: [film, master] });
    const page = mediaOf(tab);
    expect(page.items.filter((item) => page.picked.has(item.key)).map(urlsOf)).toEqual([[master.url]]);
  });
});

describe("数量很多", () => {
  /** 编号从 5000 起，不与 720 这样的画质相混。 */
  const many = (count: number, from = 0): PageResource[] =>
    Array.from({ length: count }, (_, index) => {
      const n = 5000 + from + index;
      return resource({ id: `r${n}`, url: `https://cdn.example.com/list/${n}/film-${n}.mp4`, size: n * MB });
    });

  test("超出上限：先丢重复的签名，列出来的都还在", () => {
    const tab = newTab();
    const signed = Array.from({ length: 30 }, (_, index) =>
      resource({ id: `s${index}`, url: `https://cdn.example.com/f/story.mp4?token=${index}`, size: 90 * MB }),
    );
    receiveResources(tab, { reset: true, added: [...signed, ...many(MAX_RESOURCES - 1)] });
    expect(mediaOf(tab).items.length).toBe(MAX_RESOURCES);
    expect(urlsOf(mediaOf(tab).items[0])).toEqual(["https://cdn.example.com/f/story.mp4?token=29"]);
  });

  test("超出上限：丢掉「其他」里最小的，勾选的不丢", () => {
    const tab = newTab();
    const jingle = resource({ id: "jingle", url: "https://cdn.example.com/ui/jingle.mp3", kind: "audio", size: 20_000, durationMs: 900 });
    const kept = resource({ id: "kept", url: "https://cdn.example.com/ui/kept-sound.mp3", kind: "audio", size: 10_000, durationMs: 800 });
    receiveResources(tab, { reset: true, added: [jingle, kept, ...many(MAX_RESOURCES - 2)] });
    const keyOf = (url: string) => mediaOf(tab).items.find((item) => urlsOf(item).includes(url))?.key;
    pick(tab, [keyOf(kept.url) ?? ""], true);
    receiveResources(tab, { reset: false, added: many(1, MAX_RESOURCES) });
    expect(mediaOf(tab).items.length).toBe(MAX_RESOURCES);
    expect(keyOf(jingle.url)).toBe(undefined);
    expect(keyOf(kept.url)).not.toBe(undefined);
    expect(mediaOf(tab).picked.size).toBe(1);
  });

  test("已有 1000 个时，再来一批的处理不到 16 毫秒", () => {
    const tab = newTab();
    receiveResources(tab, { reset: true, added: many(MAX_RESOURCES - 60) });
    pick(tab, mediaOf(tab).items.slice(0, 20).map(({ key }) => key), true);
    // 一批里有新的，也有补上大小与时长的旧资源；取几次里最快的，不受别的进程影响。
    const times = [0, 1, 2, 3, 4].map((round) => {
      const added = [...many(12, MAX_RESOURCES + round * 12), ...many(20, round * 20).map((item) => ({ ...item, durationMs: 60_000 + round }))];
      const start = performance.now();
      receiveResources(tab, { reset: false, added });
      return performance.now() - start;
    });
    expect(Math.min(...times)).toBeLessThan(16);
    expect(mediaOf(tab).items.length).toBe(MAX_RESOURCES);
  });
});
