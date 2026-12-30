// 资源面板：每项写清是什么，多选下载，载入中逐批出现时不跳动、不丢勾选。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import type { PageResource } from "../../component";
import { discover, openResources, openWeb, requestDownload, row, rows, SHEET, TITLE } from "./harness";
import { MB } from "./samples";

const FILM: Partial<PageResource> = {
  id: "film",
  url: "https://cdn.example.com/films/aurora.mp4",
  name: "aurora-night.mp4",
  size: 900 * MB,
  height: 1080,
  width: 1920,
  durationMs: 5_400_000,
};
const SONG: Partial<PageResource> = {
  id: "song",
  url: "https://cdn.example.com/music/theme-song.mp3",
  kind: "audio",
  name: "theme-song.mp3",
  mime: "audio/mpeg",
  size: 8 * MB,
  durationMs: 215_000,
};
const GUIDE: Partial<PageResource> = {
  id: "guide",
  url: "https://files.example.com/guide.pdf",
  kind: "file",
  name: "guide.pdf",
  size: 2 * MB,
};
const SPOT: Partial<PageResource> = {
  id: "spot",
  url: "https://ads.example.net/spot-a.mp4",
  name: "spot-a.mp4",
  size: 3 * MB,
  durationMs: 15_000,
};

const DOWNLOAD = "id:media-download";
const names = (labels: { label: string }[]): string[] => labels.map(({ label }) => label.split(", ")[0] ?? "");

describe("内容", () => {
  test("没有资源时也能打开，写明怎么做，没有下载按钮", async () => {
    const { app, says } = await openWeb();
    await app.press("id:browser-resources");
    await app.waitFor(SHEET);
    expect(says("播放视频后再看这里。")).toBe(true);
    expect(app.shows(DOWNLOAD)).toBe(false);
  });

  test("每项写类型、清晰度、时长、大小与来源域名", async () => {
    const { app } = await openResources([FILM, SONG, GUIDE]);
    expect(rows(app).map(({ label }) => label)).toEqual([
      "aurora-night.mp4, 视频 · 1080p · 1.5\u00a0小时 · 900.0\u00a0MB · cdn.example.com",
      "theme-song.mp3, 音频 · 3\u00a0分钟 · 8.0\u00a0MB · cdn.example.com",
      "guide.pdf, PDF · 2.0\u00a0MB · files.example.com",
    ]);
  });

  test("受保护的只说明，没有勾选框，也没有下载按钮", async () => {
    const { app, says } = await openResources([{ url: "https://drm.example.com/a/main.mpd", kind: "dash", protected: true }]);
    expect(says("受保护，无法下载")).toBe(true);
    expect(rows(app)).toEqual([]);
    expect(app.shows(DOWNLOAD)).toBe(false);
  });

  test("广告片段收在「其他」里，展开才看得到；收起后仍写着选了几项", async () => {
    const { app, says } = await openResources([FILM, SPOT]);
    expect(names(rows(app))).toEqual(["aurora-night.mp4"]);
    await app.press("id:media-other");
    expect(names(rows(app))).toEqual(["aurora-night.mp4", "spot-a.mp4"]);
    await app.press("id:media-pick:spot-a.mp4");
    await app.press("id:media-other");
    expect(names(rows(app))).toEqual(["aurora-night.mp4"]);
    expect(says("已选 1 项")).toBe(true);
    expect(app.texts(DOWNLOAD)).toEqual(["下载 2 项"]);
  });
});

describe("选择与下载", () => {
  test("只有一个时直接勾好；下载后收起面板", async () => {
    const { app, fake } = await openResources([{ ...FILM, name: "88213.mp4" }]);
    expect(rows(app).map(({ checked }) => checked)).toEqual([true]);
    await app.press(DOWNLOAD);
    await app.waitFor(SHEET, { state: "gone" });
    const [call] = fake.argsOf<{ tabId: string; items: unknown }>("browser.download");
    // 文件名只是编号，用网页标题。
    expect(call?.items).toEqual([{ url: FILM.url, fileName: TITLE, size: FILM.size }]);
  });

  test("选三项一起下载，次序与列表一致；没选时按钮写明先做什么", async () => {
    const { app, fake } = await openResources([FILM, SONG, GUIDE]);
    expect(app.texts(DOWNLOAD)).toEqual(["先勾选要下载的内容"]);
    expect(app.enabled(DOWNLOAD)).toBe(false);
    await app.press("id:media-pick:guide.pdf");
    await app.press("id:media-pick:aurora-night.mp4");
    await app.press("id:media-pick:theme-song.mp3");
    expect(app.texts(DOWNLOAD)).toEqual(["下载 3 项"]);
    await app.press(DOWNLOAD);
    await app.waitFor(SHEET, { state: "gone" });
    const [call] = fake.argsOf<{ items: { url: string }[] }>("browser.download");
    expect(call?.items.map(({ url }) => url)).toEqual([FILM.url, SONG.url, GUIDE.url]);
    // 再打开时重新选，不会把同样的再下一遍。
    await app.press("id:browser-resources");
    await app.waitFor(SHEET);
    expect(rows(app).some(({ checked }) => checked)).toBe(false);
  });

  test("换一种画质：同时勾上，下载的是选中的那个", async () => {
    const low = "https://cdn.example.com/show/pilot_480p.mp4";
    const { app, fake } = await openResources([
      FILM,
      { url: "https://cdn.example.com/show/pilot_1080p.mp4", name: "pilot_1080p.mp4", size: 400 * MB, durationMs: 5_000_000 },
      { url: low, name: "pilot_480p.mp4", size: 90 * MB, durationMs: 5_000_000 },
    ]);
    await app.press("id:media-quality:pilot_1080p.mp4");
    await app.waitFor("text:480p");
    await app.press("text:480p");
    await app.waitUntil(() => row(app, "pilot_480p.mp4")?.checked === true);
    await app.press(DOWNLOAD);
    await app.waitFor(SHEET, { state: "gone" });
    const [call] = fake.argsOf<{ items: { url: string }[] }>("browser.download");
    expect(call?.items.map(({ url }) => url)).toEqual([low]);
  });

  test("引擎需要确认时：面板还在收起，新建下载就已经排上", async () => {
    const { app } = await openResources([FILM]);
    await app.press(DOWNLOAD);
    await requestDownload(app, "film");
    await app.waitFor(SHEET, { state: "gone" });
    await app.waitFor("id:new-task");
    expect(app.texts("id:new-task").join()).toContain("film.zip");
  });

  test("没有交给引擎：写明原因，勾选还在，可以再试", async () => {
    const { app, fake, until } = await openResources([FILM, SONG]);
    fake.fail("browser.download", new BridgeError("notFound", "tab not found"));
    await app.press("id:media-pick:aurora-night.mp4");
    await app.press(DOWNLOAD);
    await until("要找的内容已经不在了");
    expect(app.shows(SHEET)).toBe(true);
    expect(row(app, "aurora-night.mp4")?.checked).toBe(true);
    await app.press(DOWNLOAD);
    await app.waitFor(SHEET, { state: "gone" });
    expect(fake.argsOf("browser.download").length).toBe(2);
  });

  test("没等结果就关掉面板：失败时在网页上提示，再打开时没有旧的原因", async () => {
    const { app, fake, until, says } = await openResources([FILM, SONG]);
    await app.press("id:media-pick:aurora-night.mp4");
    const release = fake.hold("browser.download");
    fake.fail("browser.download", new BridgeError("notFound", "tab not found"));
    await app.press(DOWNLOAD);
    await app.back();
    await app.waitFor(SHEET, { state: "gone" });
    release();
    await until("要找的内容已经不在了");
    await app.press("id:browser-resources");
    await app.waitFor(SHEET);
    expect(app.texts("id:media-sheet").some((text) => text.includes("要找的内容已经不在了"))).toBe(false);
    expect(says("下载 1 项")).toBe(true);
  });

  test("没等结果就关掉面板：交给引擎之后不留下勾选", async () => {
    const { app, fake } = await openResources([FILM, SONG]);
    await app.press("id:media-pick:aurora-night.mp4");
    const release = fake.hold("browser.download");
    await app.press(DOWNLOAD);
    await app.back();
    await app.waitFor(SHEET, { state: "gone" });
    release();
    await app.waitUntil(() => fake.argsOf("browser.download").length === 1);
    await app.press("id:browser-resources");
    await app.waitFor(SHEET);
    await app.waitUntil(() => rows(app).every(({ checked }) => !checked));
    expect(app.texts(DOWNLOAD)).toEqual(["先勾选要下载的内容"]);
  });
});

describe("载入中逐批出现", () => {
  test("又来新资源：原有的行不换位置，勾选不丢，新的接在后面", async () => {
    const { app } = await openResources([SONG, GUIDE]);
    await app.press("id:media-pick:guide.pdf");
    const before = app.layout("id:media:guide.pdf");
    await discover(app, [FILM, SPOT]);
    await app.waitUntil(() => rows(app).length === 3);
    expect(names(rows(app))).toEqual(["theme-song.mp3", "guide.pdf", "aurora-night.mp4"]);
    expect(app.layout("id:media:guide.pdf")).toEqual(before);
    expect(row(app, "guide.pdf")?.checked).toBe(true);
    // 补上大小也不动。
    await discover(app, [{ ...GUIDE, size: 3 * MB }]);
    expect(row(app, "guide.pdf")).toEqual({ label: "guide.pdf, PDF · 3.0\u00a0MB · files.example.com", checked: true });
  });

  test("面板开着时换了网页：清空，不留下旧网页的勾选", async () => {
    const { app, says } = await openResources([FILM, SONG]);
    await app.press("id:media-pick:aurora-night.mp4");
    await discover(app, [], true);
    await app.waitUntil(() => says("播放视频后再看这里。"));
    expect(app.shows(DOWNLOAD)).toBe(false);
    await discover(app, [SONG, GUIDE]);
    await app.waitUntil(() => rows(app).length === 2);
    expect(rows(app).some(({ checked }) => checked)).toBe(false);
  });
});

describe("数量很多", () => {
  test("已列出近 1000 项时又来一批：已经显示的行不重新排版，全选能选中全部", async () => {
    const many = Array.from({ length: 1000 }, (_, index) => ({
      id: `m${index}`,
      url: `https://cdn.example.com/list/${5000 + index}/film-${5000 + index}.mp4`,
      name: `film-${5000 + index}.mp4`,
      size: 5 * MB + index,
    }));
    const { app } = await openResources(many.slice(0, 980));
    const before = app.workCounts();
    await discover(app, many.slice(980));
    const after = app.workCounts();
    expect(after.textMeasures).toBe(before.textMeasures);
    expect(after.layouts - before.layouts).toBeLessThan(60);
    await app.press("id:media-all");
    expect(app.texts(DOWNLOAD)).toEqual(["下载 1000 项"]);
  });
});

describe("排版", () => {
  const long = `${"非常长的视频标题 ".repeat(20)}.mp4`;
  for (const [name, options] of [
    ["320 宽、1.6 倍字号", { width: 320, height: 640, fontScale: 1.6 }],
    ["840 宽", { width: 840, height: 900 }],
  ] as const) {
    test(`${name}：长标题与非拉丁域名放得下，按钮都在屏幕内`, async () => {
      const { app } = await openResources(
        [
          { ...FILM, name: long, url: "https://视频.例子.中国/films/aurora_1080p.mp4" },
          { ...FILM, id: "low", name: long, url: "https://视频.例子.中国/films/aurora_480p.mp4", height: 480, width: 854 },
          SONG,
          SPOT,
        ],
        options,
      );
      for (const id of [`media-pick:${long}`, `media-quality:${long}`, "media-all", "media-other", "media-download"]) {
        const box = app.layout(`id:${id}`);
        expect(box !== null && box.x >= 0 && box.x + box.width <= options.width).toBe(true);
      }
      // 画质按钮不压在名称与说明上。
      const quality = app.layout(`id:media-quality:${long}`)!;
      const pick = app.layout(`id:media-pick:${long}`)!;
      expect(quality.x >= pick.x + pick.width || quality.y >= pick.y + pick.height).toBe(true);
    });
  }
});
