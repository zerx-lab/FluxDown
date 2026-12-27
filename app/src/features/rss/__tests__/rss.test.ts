import { describe, expect, test } from "nsh/test";
import { METHOD, type RssItemActionParams, RSS_ITEM_STATUS, type RssSourceDto } from "../../../shared/protocol";
import { buildFeed, itemTitle } from "../model";
import { item, NOW, openRss, source } from "./harness";

const { new: fresh, downloaded, ignored, filtered, seeded } = RSS_ITEM_STATUS;

describe("条目流的规则", () => {
  const options = { query: "", oldestFirst: false, hideFiltered: false, now: new Date(2026, 5, 10, 12) };
  const at = (day: number) => new Date(2026, 5, day, 8).getTime() / 1000;

  test("没有发布时间的按收到时间排，不沉到最后", () => {
    const entries = buildFeed(
      [[item("a", "old", { pubDate: at(9) })], [item("b", "undated", { pubDate: 0, fetchedAt: at(10) })]],
      options,
    );
    expect(entries.map((entry) => entry.key)).toEqual(["day:today", "b\nundated", "day:yesterday", "a\nold"]);
  });

  test("两个源有相同 guid 时是两条", () => {
    const entries = buildFeed([[item("a", "1", { pubDate: at(10) })], [item("b", "1", { pubDate: at(10) })]], options);
    expect(new Set(entries.map((entry) => entry.key)).size).toBe(3);
  });

  test("没有标题时用文件名，不露出链接里的密钥", () => {
    const untitled = { title: " ", enclosureUrl: "https://a.example/dl/%E7%AC%AC1%E9%9B%86.mkv?passkey=secret", link: "" };
    expect(itemTitle(untitled)).toBe("第1集.mkv");
    expect(itemTitle({ title: "", enclosureUrl: "https://a.example/?passkey=secret", link: "" })).toBe("");
    expect(itemTitle({ title: "", enclosureUrl: "", link: "https://a.example/100%.zip" })).toBe("100%.zip");
  });
});

describe("条目流", () => {
  test("各种状态可见；缺标题、日期、大小时不显示空白或假值", async () => {
    const { app, says } = await openRss({
      sources: [source("a")],
      items: [
        item("a", "1"),
        item("a", "2", { status: downloaded, taskId: "t-iso" }),
        item("a", "3", { status: ignored }),
        item("a", "4", { status: filtered, reason: "excluded" }),
        item("a", "5", { status: downloaded, taskId: "gone" }),
        item("a", "6", { title: "", enclosureUrl: "", pubDate: 0, enclosureLength: 0 }),
        item("a", "7", { status: ignored, reason: "duplicate_torrent" }),
        item("a", "8", { reason: "torrent_fetch_failed" }),
      ],
    });
    await app.press("打开订阅页");
    await app.waitFor("id:rss-item:1");
    for (const text of ["已忽略", "命中排除词", "关联任务已删除", "没有标题的条目", "收到"]) expect(says(text)).toBe(true);
    // 商店版没有 BT，两版共用不提种子的说法。
    for (const text of ["已有相同的任务", "没有取得下载文件"]) expect(says(text)).toBe(true);
    expect(says("种子")).toBe(false);
    expect(says("1970") || says("0 B") || says("NaN")).toBe(false);
    expect(app.shows("id:rss-download:2")).toBe(false);
    expect(app.shows("id:rss-download:5")).toBe(true);
  });

  test("行内下载一次即可，失败写在这一行", async () => {
    const { app, fake, says } = await openRss({ sources: [source("a")], items: [item("a", "1"), item("a", "2")] });
    await app.press("打开订阅页");
    await app.waitFor("id:rss-download:1");
    await app.press("id:rss-download:1");
    await app.waitUntil(() => !app.shows("id:rss-download:1"));
    expect(fake.argsOf<RssItemActionParams>(METHOD.DAEMON_RSS_ITEM_ACTION)).toEqual([{ sourceId: "a", guids: ["1"], action: "download" }]);
    fake.core().respond(METHOD.DAEMON_RSS_ITEM_ACTION, () => {
      throw new Error("x");
    });
    await app.press("id:rss-download:2");
    await app.waitUntil(() => says("操作失败"));
    expect(app.shows("id:rss-download:2")).toBe(true);
  });

  test("角标读过即清，不把等待自动下载的条目改成已忽略", async () => {
    const { app, fake, arrive } = await openRss({
      sources: [source("a", { autoDownload: true })],
      items: [item("a", "1"), item("a", "2")],
    });
    await app.waitFor("订阅, 2");
    await app.press("打开订阅页");
    await app.waitUntil(() => !app.shows("订阅, 2"));
    arrive(item("a", "3", { fetchedAt: NOW + 5 }));
    await app.waitFor("id:rss-item:3");
    await app.press("下载");
    await app.waitFor("打开订阅页");
    arrive(item("a", "4", { fetchedAt: NOW + 10 }));
    await app.waitFor("订阅, 1");
    expect(fake.argsOf(METHOD.DAEMON_RSS_ITEM_ACTION)).toEqual([]);
    expect(fake.core().snapshot.daemon.rssSources[0]?.unreadCount).toBe(4);
  });

  test("按源筛选只列这个源；失败的源说明原因", async () => {
    const { app, says } = await openRss({
      sources: [source("a"), source("b", { lastError: "HTTP 403", failCount: 3 })],
      items: [item("a", "1"), item("b", "2")],
    });
    await app.press("打开订阅页");
    await app.waitFor("id:rss-item:2");
    await app.press("id:rss-chip:b");
    await app.waitUntil(() => !app.shows("id:rss-item:1"));
    expect(says("HTTP 403")).toBe(true);
  });

  test("超过一页的条目分页取全", async () => {
    // 第二页唯一的一条发布得最新，取到了就排在最前。
    const items = Array.from({ length: 501 }, (_, index) => item("a", `${index}`, { pubDate: index === 500 ? NOW : NOW - 600 - index, status: seeded }));
    const { app } = await openRss({ sources: [source("a")], items });
    await app.press("打开订阅页");
    await app.waitFor("id:rss-item:500");
  });

  test("上千条目只创建看得见的行", async () => {
    const many = (sourceId: string) => Array.from({ length: 500 }, (_, index) => item(sourceId, `${sourceId}${index}`, { pubDate: NOW - index * 60, status: seeded }));
    const { app } = await openRss({ sources: [source("a"), source("b"), source("c")], items: ["a", "b", "c"].flatMap(many) });
    await app.press("打开订阅页");
    await app.waitFor("id:rss-item:a0");
    expect(app.shows("id:rss-item:a499")).toBe(false);
    await app.scroll("id:rss-feed", 4000);
    expect(app.shows("id:rss-item:a0")).toBe(false);
    expect(app.count("历史条目") < 100).toBe(true);
  });
});

describe("订阅源", () => {
  test("规则边改边算匹配数，保存前不写到主机", async () => {
    const titles = ["番 - 01 [1080p]", "番 - 02 [1080p]", "番 - 02 [720p]", "其他"];
    const { app, fake, says, sources } = await openRss({
      sources: [source("a")],
      items: titles.map((title, index) => item("a", String(index), { title, status: seeded })),
    });
    await app.press("打开规则");
    await app.waitUntil(() => says("匹配 4 条中的 4 条"));
    await app.type("id:rss-include", "番");
    await app.waitUntil(() => says("匹配 4 条中的 3 条"));
    expect(says("未含包含词")).toBe(true);
    await app.press("id:rss-smart");
    await app.waitUntil(() => says("匹配 4 条中的 2 条"));
    expect(says("该集已有版本")).toBe(true);
    expect(fake.argsOf(METHOD.DAEMON_RSS_UPDATE_SOURCE)).toEqual([]);
    await app.press("id:rss-rules-save");
    await app.waitUntil(() => sources()[0]?.includePattern === "番");
    expect(sources()[0]).toMatchObject({ smartEpisode: true, name: "源 a", autoDownload: false });
  });

  test("打开自动下载时先问清积下的条目；只下载之后的就把它们忽略", async () => {
    const { app, fake, sources } = await openRss({ sources: [source("a")], items: [item("a", "1")] });
    const asked: string[] = [];
    app.onDialog((dialog) => {
      asked.push(dialog.title ?? "");
      return "只下载之后的新条目";
    });
    await app.press("打开源");
    await app.waitFor("id:rss-auto");
    await app.press("id:rss-auto");
    await app.waitUntil(() => sources()[0]?.autoDownload === true);
    expect(asked).toHaveLength(1);
    expect(fake.argsOf<RssItemActionParams>(METHOD.DAEMON_RSS_ITEM_ACTION)).toMatchObject([{ sourceId: "a", action: "readAll" }]);
  });

  test("保存失败恢复原值并说明", async () => {
    const { app, fake, says, sources } = await openRss({ sources: [source("a")], items: [] });
    fake.core().respond(METHOD.DAEMON_RSS_UPDATE_SOURCE, () => {
      throw new Error("x");
    });
    await app.press("打开源");
    await app.waitFor("id:rss-enabled");
    await app.press("id:rss-enabled");
    await app.waitUntil(() => says("操作失败"));
    expect(sources()[0]?.enabled).toBe(true);
    expect(app.accessibility("id:rss-enabled")?.checked).toBe("true");
  });
});

describe("添加订阅源", () => {
  const response = { url: "https://n.example/feed", feedTitle: "新源", error: "", items: [item("", "1"), item("", "2")] };

  test("抓取失败保留输入并说明原因；成功后预览、保存", async () => {
    let error = "HTTP 404";
    const { app, fake, says } = await openRss({
      sources: [],
      items: [],
      before: (host) => host.core().respond(METHOD.DAEMON_RSS_VALIDATE, () => ({ ...response, error, items: error === "" ? response.items : [] })),
    });
    await app.press("添加源");
    await app.type("id:rss-new-url", "https://n.example/feed");
    await app.press("id:rss-check");
    await app.waitUntil(() => says("HTTP 404"));
    expect(app.shows("id:rss-subscribe")).toBe(false);
    error = "";
    await app.press("id:rss-check");
    await app.waitFor("id:rss-subscribe");
    expect(says("匹配 2 条中的 2 条")).toBe(true);
    await app.press("id:rss-subscribe");
    await app.waitUntil(() => says("已添加订阅"));
    expect(fake.argsOf<RssSourceDto>(METHOD.DAEMON_RSS_CREATE_SOURCE)).toMatchObject([
      { url: "https://n.example/feed", name: "新源", autoDownload: true },
    ]);
  });

  test("抓取后改了地址，必须重新抓取", async () => {
    const { app } = await openRss({
      sources: [],
      items: [],
      before: (host) => host.core().respond(METHOD.DAEMON_RSS_VALIDATE, () => response),
    });
    await app.press("添加源");
    await app.type("id:rss-new-url", "https://n.example/feed");
    await app.press("id:rss-check");
    await app.waitFor("id:rss-subscribe");
    await app.type("id:rss-new-url", "2");
    await app.waitFor("id:rss-check");
    expect(app.shows("id:rss-subscribe")).toBe(false);
  });
});
