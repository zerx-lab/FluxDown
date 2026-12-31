import { describe, expect, test } from "nsh/test";
import type { FakeHost } from "../../../bridge/fake/host";
import { METHOD } from "../../../shared/protocol";
import { change, openTask, PROPERTIES, type Screen } from "./harness";

const MIB = 1024 * 1024;
const edits = (fake: FakeHost) => fake.argsOf(METHOD.DAEMON_TASK_EDIT);

describe("原位编辑", () => {
  test("限速只提交改动的字段", async () => {
    const { app, fake } = await openTask("t-iso");
    await app.press("id:task-limit");
    await app.type("id:task-limit-input", "2");
    await app.press("id:task-limit-editor-save");
    await app.waitUntil(() => edits(fake).length === 1);
    expect(edits(fake)).toEqual([{ taskId: "t-iso", expectedRevision: "r1", downloadLimitBps: 2048 }]);
    await app.waitUntil(() => !app.shows("id:task-limit-editor"));
  });

  test("还没有答复时再按回车，不重复提交", async () => {
    const { app, fake } = await openTask("t-paused");
    await app.press("id:task-tags");
    await app.type("id:task-tags-input", "我的");
    const release = fake.hold(METHOD.DAEMON_TASK_EDIT);
    await app.submit("id:task-tags-input");
    await app.waitUntil(() => edits(fake).length === 1);
    await app.submit("id:task-tags-input");
    release();
    await app.waitFor("id:task-tags-input", { state: "gone" });
    expect(edits(fake)).toHaveLength(1);
  });

  test("速度按 Mbps 显示时，限速仍按字节写，与输入框一致", async () => {
    const limited = { ...PROPERTIES, downloadLimitBps: 2 * MIB };
    const { app, until } = await openTask("t-iso", (core) => change(core, "t-iso", { properties: limited }), {
      params: { prefs: { "mobile.speed_unit": "bits" } },
    });
    await until("2.0\u00a0MB/s");
    await app.press("id:task-more");
    await app.press("role:menuitem[下载限速]");
    await app.waitFor("role:button[限制为 2.0\u00a0MB/s]");
  });

  test("有计划的任务写明何时开始，可以取消计划", async () => {
    const scheduledAt = 4_102_444_800;
    const { app, fake, until } = await openTask("t-paused", (core) =>
      change(core, "t-paused", { properties: { ...PROPERTIES, scheduledAt } }),
    );
    await until("将在 2100-01-01");
    await until("下次打开后开始");
    await app.press("id:task-schedule");
    await app.press("text:不定时");
    await app.waitUntil(() => edits(fake).length === 1);
    expect(edits(fake)).toEqual([{ taskId: "t-paused", expectedRevision: "r1", scheduledAt: 0 }]);
  });

  test("计划开始时间按选中的时刻提交", async () => {
    const time = new Date(2026, 11, 24, 15).getTime();
    const { app, fake } = await openTask("t-paused", undefined, { clock: { time } });
    await app.press("id:task-schedule");
    await app.press("text:今天 23:00");
    await app.waitUntil(() => edits(fake).length === 1);
    expect(edits(fake)).toEqual([
      { taskId: "t-paused", expectedRevision: "r1", scheduledAt: new Date(2026, 11, 24, 23).getTime() / 1000 },
    ]);
  });

  test("任务在另一台主机上时写出它的名字，计划不提手机", async () => {
    const { until, says } = await openTask(
      "t-paused",
      (core) => change(core, "t-paused", { properties: { ...PROPERTIES, scheduledAt: 4_102_444_800 } }),
      { currentId: "nas" },
    );
    await until("在「书房 NAS」上");
    await until("将在 2100-01-01");
    expect(says("下次打开后开始")).toBe(false);
  });

  test("已完成的任务说明为什么不能改线程数", async () => {
    const { app, until } = await openTask("t-photo");
    await app.press("id:task-tab-connections");
    await until("任务已完成，这些设置不能再改");
    expect(app.shows("role:button[线程数]")).toBe(false);
  });

  test("点链接是复制，换链接另有一行", async () => {
    const { app, fake } = await openTask("t-paused");
    await app.press("id:task-link");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    expect(app.shows("id:task-link-editor")).toBe(false);
    await app.press("id:task-link-edit");
    await app.waitFor("id:task-link-editor");
  });
});

describe("别处同时在改", () => {
  const TAGGED = { ...PROPERTIES, tags: ["漫画"] };
  const tagsOf = ({ core }: Screen) => core.task("t-paused").properties?.tags;

  /** 标签框里写好「我的」，还没保存。 */
  async function editTags(): Promise<Screen> {
    const screen = await openTask("t-paused", (core) => change(core, "t-paused", { properties: TAGGED }));
    await screen.app.press("id:task-tags");
    expect(screen.app.value("id:task-tags-input")).toBe("漫画");
    await screen.app.clear("id:task-tags-input");
    await screen.app.type("id:task-tags-input", "我的");
    return screen;
  }

  test("属性取到之前不能改，免得拿空白盖掉原值", async () => {
    let release = () => {};
    const { app } = await openTask("t-paused", (core, fake) => {
      change(core, "t-paused", { properties: TAGGED });
      release = fake.hold(METHOD.DAEMON_TASK_EDIT_INFO);
    });
    await app.waitFor("id:task-tags");
    expect(app.enabled("id:task-tags")).toBe(false);
    release();
    await app.waitUntil(() => app.enabled("id:task-tags"));
    await app.press("id:task-tags");
    expect(app.value("id:task-tags-input")).toBe("漫画");
  });

  test("改的是同一项：先问，选「用我的」才覆盖", async () => {
    const screen = await editTags();
    const { app, core, until } = screen;
    change(core, "t-paused", { properties: { ...PROPERTIES, tags: ["连载"] } });
    await app.press("id:task-tags-editor-save");
    await until("保留哪一个");
    expect(tagsOf(screen)).toEqual(["连载"]);
    await app.press("id:task-tags-editor-mine");
    await app.waitUntil(() => !app.shows("id:task-tags-editor"));
    expect(tagsOf(screen)).toEqual(["我的"]);
  });

  test("选「用最新的」换成主机上的值，接着编辑", async () => {
    const screen = await editTags();
    const { app, core, until } = screen;
    change(core, "t-paused", { properties: { ...PROPERTIES, tags: ["连载"] } });
    await app.press("id:task-tags-editor-save");
    await until("保留哪一个");
    await app.press("id:task-tags-editor-latest");
    expect(app.value("id:task-tags-input")).toBe("连载");
    await app.type("id:task-tags-input", ", 我的");
    await app.press("id:task-tags-editor-save");
    await app.waitUntil(() => !app.shows("id:task-tags-editor"));
    expect(tagsOf(screen)).toEqual(["连载", "我的"]);
  });

  test("中途去改别的再回来：仍以当初的值为准，照样先问", async () => {
    const screen = await editTags();
    const { app, core, until } = screen;
    await app.press("id:task-limit");
    change(core, "t-paused", { properties: { ...PROPERTIES, tags: ["连载"] } });
    await app.press("id:task-tags");
    expect(app.value("id:task-tags-input")).toBe("我的");
    await app.press("id:task-tags-editor-save");
    await until("保留哪一个");
    expect(tagsOf(screen)).toEqual(["连载"]);
  });

  test("改的是另一项：照常保存，两边的改动都在", async () => {
    const { app, core } = await editTags();
    change(core, "t-paused", { properties: { ...TAGGED, category: "movies" } });
    await app.press("id:task-tags-editor-save");
    await app.waitUntil(() => !app.shows("id:task-tags-editor"));
    expect(core.task("t-paused").properties).toEqual({ ...PROPERTIES, category: "movies", tags: ["我的"] });
  });

  test("限速也一样", async () => {
    const { app, core, until } = await openTask("t-paused");
    await app.press("id:task-limit");
    await app.type("id:task-limit-input", "2");
    change(core, "t-paused", { properties: { ...PROPERTIES, downloadLimitBps: MIB } });
    await app.press("id:task-limit-editor-save");
    await until("保留哪一个");
    expect(core.task("t-paused").properties?.downloadLimitBps).toBe(MIB);
    await app.press("id:task-limit-editor-mine");
    await app.waitUntil(() => !app.shows("id:task-limit-editor"));
    expect(core.task("t-paused").properties?.downloadLimitBps).toBe(2048);
  });

  test("另存一处的限速没有版本号，也先比较再写", async () => {
    const { app, core, fake, until } = await openTask("t-paused", (core) => {
      change(core, "t-paused", { url: "magnet:?xt=urn:btih:00" });
      core.respond(METHOD.DAEMON_TASK_SET_BT_LIMITS, () => ({ ok: true }));
    });
    const limits = () => fake.argsOf(METHOD.DAEMON_TASK_SET_BT_LIMITS);
    await app.press("id:task-limit");
    await app.type("id:task-limit-input", "2");
    change(core, "t-paused", { btDownloadLimitBps: MIB });
    await app.press("id:task-limit-editor-save");
    await until("保留哪一个");
    expect(limits()).toEqual([]);
    await app.press("id:task-limit-editor-mine");
    await app.waitUntil(() => limits().length === 1);
    expect(limits()).toEqual([{ taskId: "t-paused", downloadLimitBps: 2048 }]);
  });
});

describe("请求头与 Cookie", () => {
  const AGENT = { taskId: "t-failed", expectedRevision: "r1", userAgent: "Test/1.0" };

  test("不动机密内容，清除 Cookie 要明说", async () => {
    const { app, fake } = await openTask("t-failed");
    await app.press("role:button[修改请求头]");
    await app.type("id:task-user-agent", "Test/1.0");
    await app.press("id:task-cookie-clear");
    await app.press("id:task-request-editor-save");
    await app.waitUntil(() => edits(fake).length === 1);
    expect(edits(fake)).toEqual([{ ...AGENT, cookies: "" }]);
  });

  for (const [name, left] of [["误输再删光", ""], ["只剩空格", "  "]] as const) {
    test(`${name}不会清除 Cookie`, async () => {
      const { app, fake } = await openTask("t-failed");
      await app.press("role:button[修改请求头]");
      await app.type("id:task-cookie", "a");
      await app.clear("id:task-cookie");
      if (left !== "") await app.type("id:task-cookie", left);
      await app.type("id:task-user-agent", "Test/1.0");
      await app.press("id:task-request-editor-save");
      await app.waitUntil(() => edits(fake).length === 1);
      expect(edits(fake)).toEqual([AGENT]);
    });
  }

  test("主机没有打码的登录请求头先遮住；只是看一眼不算修改", async () => {
    const { app, fake } = await openTask("t-failed", undefined, { edit: { headers: { "X-Session-Id": "hunter2" } } });
    const exposed = () => (JSON.stringify(app.accessibility()) + app.texts().join()).includes("hunter2");
    await app.press("role:button[修改请求头]");
    await app.waitFor("role:button[显示内容 请求头]");
    // 不让底部的操作区盖住按钮。
    await app.scroll("role:button[显示内容 请求头]", 200);
    expect(exposed()).toBe(false);
    await app.press("role:button[显示内容 请求头]");
    expect(app.value("id:task-headers")).toBe("X-Session-Id: hunter2");
    await app.type("id:task-user-agent", "Test/1.0");
    await app.press("id:task-request-editor-save");
    await app.waitUntil(() => edits(fake).length === 1);
    expect(edits(fake)).toEqual([AGENT]);
  });

  test("已经打码的照常显示；写进新的登录信息时不会中途遮住", async () => {
    const { app } = await openTask("t-failed");
    await app.press("role:button[修改请求头]");
    await app.waitFor("id:task-headers");
    expect(app.value("id:task-headers")).toBe("Authorization: ********");
    await app.type("id:task-headers", "\nX-Token: mine");
    expect(app.value("id:task-headers")).toBe("Authorization: ********\nX-Token: mine");
  });

  test("没动过的请求头不检查也不提交", async () => {
    const { app, fake } = await openTask("t-failed", undefined, { edit: { headers: { "X-Note": "a\u0007b" } } });
    await app.press("role:button[修改请求头]");
    await app.type("id:task-user-agent", "Test/1.0");
    await app.press("id:task-request-editor-save");
    await app.waitUntil(() => edits(fake).length === 1);
    expect(edits(fake)).toEqual([AGENT]);
  });
});

describe("断线", () => {
  test("内容仍在，不能开始修改", async () => {
    const { app, core, says } = await openTask("t-iso");
    expect(app.enabled("id:task-limit")).toBe(true);
    core.disconnect();
    await app.waitUntil(() => !app.enabled("id:task-limit"));
    expect(says("ubuntu-26.04-desktop-arm64.iso")).toBe(true);
  });

  test("编辑到一半断线：按回车也不发出，输入不丢", async () => {
    const { app, core, fake, until } = await openTask("t-paused");
    await app.press("id:task-tags");
    await app.type("id:task-tags-input", "漫画");
    core.disconnect();
    await app.waitUntil(() => !app.enabled("id:task-tags-editor-save"));
    await app.submit("id:task-tags-input");
    await until("没有连上");
    expect(edits(fake)).toEqual([]);
    expect(app.value("id:task-tags-input")).toBe("漫画");
  });

  test("计划面板开着时断线：选了也不发出", async () => {
    const { app, core, fake, until } = await openTask("t-paused");
    await app.press("id:task-schedule");
    await app.waitFor("text:1 小时后");
    core.disconnect();
    await app.press("text:1 小时后");
    await until("没有连上");
    expect(edits(fake)).toEqual([]);
  });
});
