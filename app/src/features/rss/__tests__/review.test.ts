// 换主机、离开页面、应用退到后台时，操作落在哪里、结果怎样说明。
import { type App, describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import { createFakeHost, type FakeHost } from "../../../bridge/fake/host";
import { sampleTask } from "../../../bridge/fake/samples";
import { METHOD, type RssItemActionParams, RSS_ITEM_STATUS } from "../../../shared/protocol";
import { openUnqueued } from "../../../shell/__tests__/harness";
import { item, type Opened, openRss, source } from "./harness";

const { downloaded, filtered } = RSS_ITEM_STATUS;

/** 云同步来的订阅在各主机上 id 相同。返回这台主机收到的写操作。 */
function shareWith(fake: FakeHost, hostId: string): string[] {
  const core = fake.core(hostId);
  const received: string[] = [];
  core.replace({ ...core.snapshot, daemon: { ...core.snapshot.daemon, rssSources: [source("a", { unreadCount: 1 })], rssItemRevisions: {} } });
  core.respond(METHOD.DAEMON_RSS_GET_ITEMS, () => [item("a", "1")]);
  for (const method of [METHOD.DAEMON_RSS_DELETE_SOURCE, METHOD.DAEMON_RSS_UPDATE_SOURCE, METHOD.DAEMON_RSS_ITEM_ACTION]) {
    core.respond(method, () => {
      received.push(method);
      return { ok: true };
    });
  }
  return received;
}

const pause = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/** 按 `press`，在弹出的确认框里先等应用换到 NAS、旧会话关闭，再选 `answer`。 */
async function switchWhileAsking(press: string, answer: string): Promise<{ app: App; asked: string[]; local: string[]; nas: string[] }> {
  const fake = createFakeHost();
  const local = shareWith(fake, "local");
  const nas = shareWith(fake, "nas");
  const { app } = await openUnqueued(fake, "./fixtures/rss.tsx", { height: 2400 });
  const asked: string[] = [];
  const closed = () => fake.calls.some(({ name }) => name === "session.close");
  const switched = async () => {
    fake.emit("open", { target: "downloads", hostId: "nas" });
    for (let tries = 0; tries < 200 && !closed(); tries += 1) await pause(20);
    expect(closed()).toBe(true);
    return answer;
  };
  // 确认框开着时每来一次推送，测试工具都会为同一个框再问一遍；只换一次主机。
  let answering: Promise<string> | undefined;
  app.onDialog((dialog) => {
    if (answering === undefined) {
      asked.push(dialog.title ?? "");
      answering = switched();
    }
    return answering;
  });
  await app.waitFor("打开源");
  await app.press("打开源");
  await app.waitFor(press);
  await app.press(press);
  return { app, asked, local, nas };
}

describe("换主机", () => {
  const says = (app: App, text: string) => app.texts().some((shown) => shown.includes(text));

  test("确认删除时已换主机：两台都不删，并说明是哪台没有执行", async () => {
    const { app, asked, local, nas } = await switchWhileAsking("id:rss-delete", "删除订阅");
    await app.waitUntil(() => says(app, "「本机」"));
    expect(asked).toEqual(["从「本机」删除「源 a」？"]);
    expect([local, nas]).toEqual([[], []]);
  });

  test("打开自动下载的确认期间换了主机：另一台的条目与设置都不变", async () => {
    const { app, local, nas } = await switchWhileAsking("id:rss-auto", "只下载之后的新条目");
    await app.waitUntil(() => says(app, "「本机」"));
    expect([local, nas]).toEqual([[], []]);
  });

  test("没提交的输入存到原来的主机", async () => {
    let received: string[] = [];
    const { app, fake, sources } = await openRss({
      sources: [source("a")],
      items: [],
      before: (host) => {
        received = shareWith(host, "nas");
      },
    });
    await app.press("打开源");
    await app.waitFor("id:rss-cookies");
    await app.type("id:rss-cookies", "sid=new");
    fake.emit("open", { target: "downloads", hostId: "nas" });
    await app.waitUntil(() => sources()[0]?.cookies === "sid=new");
    await app.wait(300);
    expect(received).toEqual([]);
  });

  test("添加订阅源的面板：同意切换后随旧主机关闭", async () => {
    const { app, fake } = await openRss({ sources: [], items: [], before: (host) => void shareWith(host, "nas") });
    await app.press("添加源");
    await app.type("id:rss-new-url", "https://n.example/feed");
    app.onDialog(() => "切换");
    fake.emit("open", { target: "downloads", hostId: "nas" });
    await app.waitFor("id:rss-new-url", { state: "gone" });
  });
});

describe("下载的结果", () => {
  const PROBLEM = "主机没有建立下载任务";
  const done = { ...item("a", "1"), status: downloaded, taskId: "t9" };

  /** 主机接受命令，但一直没有结果。 */
  async function startDownload(): Promise<Opened & { finish: () => void }> {
    const opened = await openRss({ sources: [source("a")], items: [item("a", "1")], screen: { clock: {} } });
    const { app, fake } = opened;
    const core = fake.core();
    core.respond(METHOD.DAEMON_RSS_ITEM_ACTION, () => ({ ok: true, done: 1, failed: 0 }));
    await app.press("打开订阅页");
    await app.waitFor("id:rss-download:1");
    await app.press("id:rss-download:1");
    const finish = () => {
      core.respond(METHOD.DAEMON_RSS_GET_ITEMS, () => [done]);
      core.daemon({ type: "taskChanged", data: sampleTask({ taskId: "t9", fileName: "1.iso", status: 1 }) });
      core.daemon({ type: "engine", data: { type: "rssItemsChanged", sourceId: "a", items: [done], notifyTitles: [] } });
    };
    return { ...opened, finish };
  }

  test("超时后才建成任务：不再显示旧错误", async () => {
    const { app, says, finish } = await startDownload();
    await app.clock!.runFor(80_000);
    expect(says(PROBLEM)).toBe(true);
    finish();
    await app.clock!.runFor(3_000);
    expect(says("下载中")).toBe(true);
    expect(says(PROBLEM)).toBe(false);
  });

  test("在后台的时间不算，回来后按最新的条目判断", async () => {
    const { app, fake, says, finish } = await startDownload();
    fake.emit("lifecycle", { visible: false });
    await app.clock!.runFor(200_000);
    fake.emit("lifecycle", { visible: true });
    await app.clock!.runFor(3_000);
    expect(says(PROBLEM)).toBe(false);
    fake.emit("lifecycle", { visible: false });
    finish();
    await app.clock!.runFor(200_000);
    fake.emit("lifecycle", { visible: true });
    await app.clock!.runFor(90_000);
    expect(says("下载中")).toBe(true);
    expect(says(PROBLEM)).toBe(false);
  });

  test("推送丢了也先重取条目再下结论", async () => {
    const { app, fake, says } = await startDownload();
    fake.core().respond(METHOD.DAEMON_RSS_GET_ITEMS, () => [done]);
    await app.clock!.runFor(80_000);
    expect(says(PROBLEM)).toBe(false);
    expect(app.shows("id:rss-download:1")).toBe(true);
  });
});

describe("离开之后", () => {
  const gone = new BridgeError("internal", "x");

  async function saveRules(opened: Opened): Promise<() => void> {
    const { app, fake } = opened;
    await app.press("打开源");
    await app.waitFor("id:rss-rules-open");
    await app.press("id:rss-rules-open");
    await app.waitFor("id:rss-include");
    await app.type("id:rss-include", "番");
    const release = fake.hold(METHOD.DAEMON_RSS_UPDATE_SOURCE);
    await app.press("id:rss-rules-save");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_RSS_UPDATE_SOURCE).length === 1);
    await app.back();
    await app.waitFor("id:rss-include", { state: "gone" });
    return release;
  }

  test("规则没有保存成功：提示写明订阅与哪一项", async () => {
    const opened = await openRss({ sources: [source("a")], items: [] });
    opened.fake.fail(METHOD.DAEMON_RSS_UPDATE_SOURCE, gone);
    const release = await saveRules(opened);
    release();
    await opened.until("「源 a」的过滤规则没有保存");
  });

  test("输入框离开时提交、没有保存成功：提示写明订阅与哪一项", async () => {
    const { app, fake, until } = await openRss({ sources: [source("a")], items: [] });
    await app.press("打开源");
    await app.waitFor("id:rss-cookies");
    await app.type("id:rss-cookies", "sid=new");
    fake.fail(METHOD.DAEMON_RSS_UPDATE_SOURCE, gone);
    await app.back();
    await until("「源 a」的请求 Cookie没有保存");
  });

  test("迟到的保存结果不关掉上一页", async () => {
    const opened = await openRss({ sources: [source("a")], items: [] });
    const { app, sources } = opened;
    const release = await saveRules(opened);
    release();
    await app.waitUntil(() => sources()[0]?.includePattern === "番");
    await app.wait(500);
    expect(app.shows("id:rss-rules-open")).toBe(true);
  });

  test("迟到的删除结果不关掉后来打开的页", async () => {
    const { app, fake, sources } = await openRss({ sources: [source("a"), source("b")], items: [] });
    app.onDialog(() => "删除订阅");
    await app.press("打开源");
    await app.waitFor("id:rss-delete");
    const release = fake.hold(METHOD.DAEMON_RSS_DELETE_SOURCE);
    await app.press("id:rss-delete");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_RSS_DELETE_SOURCE).length === 1);
    await app.back();
    await app.waitFor("id:rss-delete", { state: "gone" });
    await app.press("下载");
    await app.waitFor("打开规则");
    await app.press("打开规则");
    await app.waitFor("id:rss-include");
    release();
    await app.waitUntil(() => sources().length === 1);
    await app.wait(500);
    expect(app.shows("id:rss-include")).toBe(true);
  });
});

describe("下载所选", () => {
  const items = [
    item("a", "1"),
    item("a", "2", { status: downloaded, taskId: "t-iso" }),
    item("a", "3", { status: filtered, reason: "excluded" }),
  ];

  async function pickAll(rows = items): Promise<Opened> {
    const opened = await openRss({ sources: [source("a")], items: rows });
    const { app } = opened;
    await app.press("打开订阅页");
    await app.waitFor("id:rss-item:2");
    await app.press("id:rss-more");
    await app.press("选择");
    await app.waitFor("id:rss-download-picked");
    await app.press("全选");
    return opened;
  }
  const sent = (fake: FakeHost) =>
    fake.argsOf<RssItemActionParams>(METHOD.DAEMON_RSS_ITEM_ACTION).flatMap((params) => (params.action === "download" ? params.guids : []));

  test("主机只接受了一部分时，没建成任务的那一条写明，不当作排队中", async () => {
    const { app, fake, says, until } = await pickAll([item("a", "1"), item("a", "2")]);
    const core = fake.core();
    core.respond(METHOD.DAEMON_RSS_ITEM_ACTION, () => {
      core.respond(METHOD.DAEMON_RSS_GET_ITEMS, () => [{ ...item("a", "1"), status: downloaded, taskId: "t9" }, item("a", "2")]);
      return { ok: true, done: 1, failed: 1 };
    });
    await app.press("id:rss-download-picked");
    await until("成功 1 项 · 失败 1 项");
    expect(says("主机没有建立下载任务")).toBe(true);
    expect(says("准备中")).toBe(false);
  });

  test("有下载过的先问；只下载新的就跳过它们", async () => {
    const { app, fake, until } = await pickAll();
    const buttons: string[] = [];
    app.onDialog((dialog) => {
      buttons.push(...dialog.buttons);
      return "只下载新的 2 条";
    });
    await app.press("id:rss-download-picked");
    await until("成功 2 项");
    expect(buttons).toContain("全部下载，其中 1 条会重新下载");
    expect(sent(fake)).toEqual(["1", "3"]);
  });

  test("取消时什么都不发，选择还在", async () => {
    const { app, fake, says } = await pickAll();
    app.onDialog(() => "取消");
    await app.press("id:rss-download-picked");
    await app.wait(300);
    expect(sent(fake)).toEqual([]);
    expect(says("已选 3 项")).toBe(true);
  });

  test("全部下载过时直接问是否重新下载", async () => {
    const { app, fake } = await pickAll([items[1]!]);
    const asked: string[] = [];
    app.onDialog((dialog) => {
      asked.push(dialog.title ?? "");
      return "重新下载";
    });
    await app.press("id:rss-download-picked");
    await app.waitUntil(() => sent(fake).length === 1);
    expect(asked).toEqual(["重新下载这 1 条？"]);
  });
});
