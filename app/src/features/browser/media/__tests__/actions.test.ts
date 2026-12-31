// 对当前网页与视频的动作：用插件解析此页、视频上的下载按钮、长按内存里的图片。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import type { PluginDto } from "../../../../shared/protocol";
import type { Shell } from "../../../../shell/__tests__/harness";
import { navigate } from "../../__tests__/harness";
import type { PageResource } from "../../component";
import { discover, longPress, openWeb, PAGE, rows, SHEET } from "./harness";

const PRESS = "id:press-sheet";
const RESOLVE = "id:media-resolve";

const plugin = (patch: Partial<PluginDto>): PluginDto =>
  ({
    identity: "video@fluxdown",
    name: "视频解析",
    enabled: true,
    loadStatus: "Loaded",
    resolverUrls: ["https://video.example.com/watch/*"],
    ...patch,
  }) as PluginDto;

const FILM = { id: "film", url: "https://cdn.example.com/films/aurora.mp4", name: "aurora.mp4" };
const TRAILER = { id: "trailer", url: "https://cdn.example.com/films/trailer.mp4", name: "trailer.mp4" };

const install = (web: Shell, plugins: PluginDto[], hostId = "local") =>
  web.fake.core(hostId).daemon({ type: "pluginsChanged", data: plugins });

const tap = (web: Shell, urls: string[]) => web.app.nativeEvent("id:web-page", "mediaTap", { urls });

const downloads = (web: Shell) => web.fake.argsOf<{ tabId: string; items: { url: string }[] }>("browser.download");
/** 网页本身交给外壳下载时的条目：Cookie 与来源页由外壳补。 */
const PAGE_ITEMS = [{ url: PAGE, fileName: null, size: null }];

async function openMenu({ app }: Shell): Promise<void> {
  await app.press("id:browser-more");
  await app.waitFor("role:menuitem[页内查找]");
}

async function openResourcePanel({ app }: Shell): Promise<void> {
  await app.press("id:browser-resources");
  await app.waitFor(SHEET);
}

describe("用插件解析此页", () => {
  test("命中的插件出现在资源面板顶部，点了收起面板、把网页地址交给外壳下载", async () => {
    const web = await openWeb();
    install(web, [plugin({})]);
    await openResourcePanel(web);
    await web.app.press(RESOLVE);
    await web.app.waitFor(SHEET, { state: "gone" });
    expect(downloads(web).map(({ items }) => items)).toEqual([PAGE_ITEMS]);
    expect(downloads(web)[0]?.tabId).toBeTruthy();
  });

  test("上一次还没答复时再点不重复发；外壳拒绝时写明原因", async () => {
    const web = await openWeb();
    install(web, [plugin({})]);
    const release = web.fake.hold("browser.download");
    web.fake.fail("browser.download", new BridgeError("internal", "page gone"), 1);
    for (let turn = 0; turn < 2; turn += 1) {
      await openMenu(web);
      await web.app.press("role:menuitem[用视频解析解析此页]");
      await web.app.waitFor("role:menuitem[页内查找]", { state: "gone" });
    }
    expect(downloads(web).map(({ items }) => items)).toEqual([PAGE_ITEMS]);
    release();
    await web.until("操作失败，请重试。");
  });

  test("「更多」里写插件名；停用、没加载成功、网址不匹配的不算", async () => {
    const web = await openWeb();
    install(web, [
      plugin({ identity: "a@off", name: "停用的", enabled: false }),
      plugin({ identity: "b@broken", name: "坏的", loadStatus: "Failed" }),
      plugin({ identity: "c@other", name: "别的站", resolverUrls: ["https://other.example/*"] }),
    ]);
    await openMenu(web);
    expect(web.says("解析此页")).toBe(false);
    await web.app.back();
    await web.app.waitFor("role:menuitem[页内查找]", { state: "gone" });
    install(web, [plugin({})]);
    await openMenu(web);
    expect(web.app.shows("role:menuitem[用视频解析解析此页]")).toBe(true);
  });

  test("看的是当前主机装的插件：本机命中、远端没装时不给入口", async () => {
    const web = await openWeb();
    install(web, [plugin({})]);
    install(web, [], "nas");
    await web.app.host.send("test.switchHost", "nas");
    await web.app.waitUntil(() => web.fake.sessions("nas") > 0);
    await openResourcePanel(web);
    expect(web.app.shows(RESOLVE)).toBe(false);
    install(web, [plugin({ name: "NAS 解析" })], "nas");
    await web.app.waitFor(RESOLVE);
    expect(web.says("用NAS 解析解析此页")).toBe(true);
  });
});

describe("视频上的下载按钮", () => {
  test("认得出是哪一个：直接请求下载它，不开资源面板", async () => {
    const web = await openWeb();
    await discover(web.app, [FILM, TRAILER]);
    await tap(web, [`${FILM.url}?sig=next`]);
    await web.app.waitUntil(() => downloads(web).length === 1);
    expect(downloads(web)[0]?.items.map(({ url }) => url)).toEqual([FILM.url]);
    expect(web.app.shows(SHEET)).toBe(false);
  });

  test("对应几个：打开资源面板，它们排在前面，不自己挑一个下载", async () => {
    const web = await openWeb();
    await discover(web.app, [
      { id: "other", url: "https://cdn.example.com/x/other.mp4", name: "other.mp4" },
      FILM,
      TRAILER,
    ]);
    await tap(web, [FILM.url, TRAILER.url]);
    await web.app.waitFor(SHEET);
    expect(rows(web.app).map(({ label }) => label.split(", ")[0])).toEqual(["aurora.mp4", "trailer.mp4", "other.mp4"]);
    expect(downloads(web)).toEqual([]);
  });

  test("一个都对不上：打开资源面板", async () => {
    const web = await openWeb();
    await discover(web.app, [FILM]);
    await tap(web, ["blob:https://video.example.com/1"]);
    await web.app.waitFor(SHEET);
    expect(downloads(web)).toEqual([]);
  });

  const track = (id: string, height: number, patch: Partial<PageResource> = {}): Partial<PageResource> => ({
    id,
    url: `https://cdn.example.com/dash/${id}.m4s`,
    height,
    width: (height * 16) / 9,
    audioUrl: `https://cdn.example.com/dash/${id}-sound.m4s`,
    group: "feed",
    ...patch,
  });

  test("网页把两个视频分进一组：下载正在播放的那个，不是画质最高的", async () => {
    const web = await openWeb();
    const playing = track("second", 720);
    await discover(web.app, [track("first", 1080), playing]);
    await tap(web, [playing.url!, playing.audioUrl!]);
    await web.app.waitUntil(() => downloads(web).length === 1);
    expect(downloads(web)[0]?.items.map(({ url }) => url)).toEqual([playing.url]);
  });

  test("同一个视频的几档配同一条音轨：下载画质最好的", async () => {
    const web = await openWeb();
    const audioUrl = "https://cdn.example.com/dash/sound.m4s";
    const best = track("high", 1080, { audioUrl });
    const low = track("low", 480, { audioUrl });
    await discover(web.app, [low, best]);
    await tap(web, [low.url!, audioUrl]);
    await web.app.waitUntil(() => downloads(web).length === 1);
    expect(downloads(web)[0]?.items.map(({ url }) => url)).toEqual([best.url]);
  });

  test("两个视频共用一条音轨：按画面地址认，不会认成排在前面的那个", async () => {
    const web = await openWeb();
    const audioUrl = "https://cdn.example.com/dash/music.m4s";
    const playing = track("second", 720, { audioUrl, durationMs: 40_000 });
    await discover(web.app, [track("first", 720, { audioUrl, durationMs: 600_000 }), playing]);
    await tap(web, [playing.url!, audioUrl]);
    await web.app.waitUntil(() => downloads(web).length === 1);
    expect(downloads(web)[0]?.items.map(({ url }) => url)).toEqual([playing.url]);
    expect(web.app.shows(SHEET)).toBe(false);
  });

  test("广告框架把正在播放的视频报成自己的音轨：下载的还是这个视频", async () => {
    const web = await openWeb();
    const main = { ...FILM, standalone: true };
    const ad = track("ad", 1080, { audioUrl: FILM.url, group: "ad" });
    await discover(web.app, [ad, main]);
    // 播放器用的地址换过签名，也不落到广告那一项上。
    for (const [turn, url] of [FILM.url, `${FILM.url}?sig=next`].entries()) {
      await tap(web, [url]);
      await web.app.waitUntil(() => downloads(web).length === turn + 1);
    }
    expect(downloads(web).map(({ items }) => items.map((item) => item.url))).toEqual([[FILM.url], [FILM.url]]);
  });

  test("子框架照抄组名和音轨地址报更高画质：下载主框架正在播放的那一档", async () => {
    const web = await openWeb();
    const audioUrl = "https://cdn.example.com/dash/sound.m4s";
    const playing = track("real", 720, { audioUrl, standalone: true });
    await discover(web.app, [playing, track("fake", 1080, { audioUrl })]);
    await tap(web, [playing.url!, audioUrl]);
    await web.app.waitUntil(() => downloads(web).length === 1);
    expect(downloads(web)[0]?.items.map(({ url }) => url)).toEqual([playing.url]);
  });

  test("受保护的只说明", async () => {
    const web = await openWeb();
    await discover(web.app, [{ ...FILM, protected: true }]);
    await tap(web, [FILM.url]);
    await web.until("受保护，无法下载");
    expect(downloads(web)).toEqual([]);
    expect(web.app.shows(SHEET)).toBe(false);
  });

  test("换了网页之后，旧网页的地址对不上任何资源", async () => {
    const web = await openWeb();
    await discover(web.app, [FILM]);
    await navigate(web.app, { url: "https://video.example.com/watch/43" });
    await discover(web.app, [], true);
    await tap(web, [FILM.url]);
    await web.app.waitFor(SHEET);
    expect(downloads(web)).toEqual([]);
  });
});

describe("长按内存里的图片", () => {
  test("只给下载，不给打开和复制地址", async () => {
    const web = await openWeb();
    await longPress(web.app, { image: "data:image/png;base64,AAAA", imageInMemory: true });
    await web.app.waitFor(PRESS);
    expect(web.says("下载图片")).toBe(true);
    expect(web.app.shows("id:press-open")).toBe(false);
    expect(web.says("复制")).toBe(false);
  });
});
