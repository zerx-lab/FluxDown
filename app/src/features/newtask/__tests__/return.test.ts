import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import { type DaemonCreateTasksParams, METHOD } from "../../../shared/protocol";
import { LINK, type Opened, type OpenOptions, openNewTask, openSheet, settle, sheetGone } from "./harness";

const SYNC_MISSING = "此设备的下载服务无法创建该项，请先更新此设备上的 FluxDown 后重试。";
const OLD = "https://files.example/old.zip";

async function openWith(text: string, options: OpenOptions = {}): Promise<Opened> {
  const opened = await openNewTask(options);
  await openSheet(opened);
  await opened.app.paste("id:new-input", { text });
  await settle(opened);
  return opened;
}

async function close(opened: Opened): Promise<void> {
  await opened.app.press("role:button[关闭]");
  await sheetGone(opened);
}

async function pickHost(opened: Opened, hostId: string): Promise<void> {
  await opened.app.press("id:new-destination");
  await opened.app.press(`id:destination-${hostId}`);
}

async function fillCookie(opened: Opened, value: string): Promise<void> {
  await opened.app.press("id:new-options");
  await opened.app.waitFor("id:new-cookies");
  await opened.app.type("id:new-cookies", value);
}

const picksTorrent: OpenOptions = {
  before: (fake) => {
    fake.handlers["files.pickTorrents"] = async () => ({ files: [{ token: "k1", name: "ubuntu.torrent", size: 2048 }] });
  },
};

describe("草稿", () => {
  test("Cookie 不进草稿，恢复时说明没有存下", async () => {
    const opened = await openWith(LINK);
    await fillCookie(opened, "sid=secret");
    await close(opened);
    expect(JSON.stringify(opened.fake.argsOf("prefs.set"))).not.toContain("secret");
    await openSheet(opened);
    expect(opened.app.value("id:new-input")).toBe(LINK);
    expect(opened.app.texts("id:new-restored").join()).toContain("Cookie");
  });

  test("只选了种子文件也能恢复和清空", async () => {
    const opened = await openNewTask(picksTorrent);
    await openSheet(opened);
    await opened.app.press("id:new-source-torrent");
    await opened.until("ubuntu.torrent");
    await close(opened);
    await openSheet(opened);
    expect(opened.says("ubuntu.torrent")).toBe(true);
    await opened.app.press("id:new-clear");
    await opened.app.waitUntil(() => !opened.says("ubuntu.torrent"));
  });

  test("「粘贴并下载」只下剪贴板里的链接，原来的草稿还在", async () => {
    const opened = await openWith(OLD, { clipboard: LINK });
    await close(opened);
    await opened.app.press("role:button[粘贴新建]");
    await opened.app.waitUntil(() => opened.made() === 1);
    await sheetGone(opened);
    expect(opened.requests().map(({ items }) => items.map((item) => item.url))).toEqual([[LINK]]);
    await openSheet(opened);
    expect(opened.app.value("id:new-input")).toBe(OLD);
  });
});

describe("离开再回来", () => {
  test("先去改密钥再回来：目标、链接与 Cookie 都还在", async () => {
    const opened = await openWith(LINK);
    await fillCookie(opened, "sid=secret");
    opened.fake.fail("session.open", new BridgeError("unauthorized", "bad key"), Number.POSITIVE_INFINITY);
    await pickHost(opened, "nas");
    await opened.app.waitFor("id:new-remedy");
    await opened.app.press("id:new-remedy");
    await opened.until("此版本没有这项内容");
    opened.fake.heal("session.open");
    await opened.app.press("role:button[关闭]");
    await opened.app.waitFor("id:new-input");
    await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    const [request] = opened.requests("nas");
    expect([request?.items[0]?.url, request?.common.cookies]).toEqual([LINK, "sid=secret"]);
  });

  test("等待时关掉面板：投到别的主机的请求照样有结果", async () => {
    const opened = await openWith(LINK);
    await pickHost(opened, "nas");
    await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await close(opened);
    expect(opened.fake.sessions("nas")).toBe(1);
    release();
    await opened.until("已添加到「书房 NAS」");
    expect(opened.made("nas")).toBe(1);
    await opened.app.waitUntil(() => opened.fake.sessions("nas") === 0);
  });

  test("没有回应又回来再提交：沿用同一编号，主机只建一份", async () => {
    const opened = await openWith(LINK);
    opened.fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("timeout", "no reply"), 2);
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await close(opened);
    release();
    await opened.until("不确定是否已经添加");
    await opened.app.press("role:button[查看]");
    await opened.app.waitFor("id:new-input");
    await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    const sent = opened.fake.argsOf<DaemonCreateTasksParams>(METHOD.DAEMON_TASK_CREATE_MANY);
    expect(new Set(sent.map(({ batchId }) => batchId)).size).toBe(1);
    expect(opened.made()).toBe(1);
  });
});

describe("几个链接一起提交", () => {
  test("链接都添加了、种子没有成功：面板留下，文件与原因还在", async () => {
    const opened = await openNewTask({
      before: (fake) => {
        picksTorrent.before!(fake);
        fake.handlers["files.submitTorrents"] = async () => ({
          created: [],
          failed: [{ name: "ubuntu.torrent", code: "ioError", message: "" }],
        });
      },
    });
    await openSheet(opened);
    await opened.app.press("id:new-source-torrent");
    await opened.until("ubuntu.torrent");
    await opened.app.paste("id:new-input", { text: `${LINK}\n${OLD}` });
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await opened.app.waitFor("id:new-reason");
    expect(opened.made()).toBe(2);
    expect(opened.app.value("id:new-input")).toBe("");
    expect(opened.app.count("id:new-file")).toBe(1);
    expect(opened.app.texts("id:new-reason").join()).toContain("ubuntu.torrent");
  });

  test("种子没有成功的原因：主机的具体原因、外壳写好的句子，都不显示原文", async () => {
    const failed = [
      { name: "a.torrent", code: "invalidArgument", message: "raw one", data: { reason: "syncFeatureMissing" } },
      { name: "b.torrent", code: "ioError", message: "raw two", text: "「b.torrent」已被移走" },
      { name: "c.torrent", code: "ioError", message: "raw three" },
    ];
    const opened = await openNewTask({
      before: (fake) => {
        picksTorrent.before!(fake);
        fake.handlers["files.submitTorrents"] = async () => ({ created: [], failed });
      },
    });
    await openSheet(opened);
    await opened.app.press("id:new-source-torrent");
    await opened.until("ubuntu.torrent");
    await opened.app.press("id:new-start-button");
    await opened.app.waitFor("id:new-reason");
    const shown = opened.app.texts("id:new-reason").join();
    expect(shown).toContain(SYNC_MISSING);
    expect(shown).toContain("「b.torrent」已被移走");
    expect(shown).not.toContain("raw");
  });

  test("放弃没有添加的之后，接着填的下载不带上次的 Cookie", async () => {
    const opened = await openWith(`${LINK}\n${OLD}`);
    await fillCookie(opened, "sid=secret");
    opened.fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("invalidArgument", "bad request"), Number.POSITIVE_INFINITY);
    await opened.app.press("id:new-start-button");
    await opened.app.waitFor("id:batch-discard");
    opened.app.onDialog(() => "放弃");
    await opened.app.press("id:batch-discard");
    await opened.app.waitFor("id:new-input");
    opened.fake.heal(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.paste("id:new-input", { text: LINK });
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await opened.app.waitUntil(() => opened.made() === 1);
    expect(opened.requests()[0]?.common.cookies ?? "").toBe("");
  });
});
