// 离开任务详情：没保存的内容先问；保存途中离开，没有成功时事后说明；任务不在了只关自己。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import { METHOD, TASK_STATUS } from "../../../shared/protocol";
import { change, openTask, PROPERTIES, type Questions, recordQuestions, type Screen } from "./harness";

const EDIT = METHOD.DAEMON_TASK_EDIT;
const RENAME = METHOD.DAEMON_TASK_RENAME;
const TABLET = { width: 1024, height: 768 };
const PAGE = "id:task-state";
const LIMIT = "id:task-limit-input";
const LINK = "id:task-link-input";
const NEW_LINK = "https://mirror.example.com/update-3.2.bin";
const LOST = "的连接中断，不确定有没有生效。";
const closed = () => new BridgeError("unavailable", "connection closed");

type Asking = Screen & Questions;

async function openAsking(...args: Parameters<typeof openTask>): Promise<Asking> {
  const screen = await openTask(...args);
  return { ...screen, ...recordQuestions(screen) };
}

/** 限速框里写好 2，还没保存。 */
async function typeLimit(options?: Parameters<typeof openTask>[2]): Promise<Asking> {
  const screen = await openAsking("t-iso", undefined, options);
  await screen.app.press("id:task-limit");
  await screen.app.type(LIMIT, "2");
  return screen;
}

describe("编辑到一半离开", () => {
  test("平板点左栏的另一个任务：先问，继续编辑时内容还在，放弃才换过去", async () => {
    const { app, asked, answer, until } = await typeLimit(TABLET);
    await app.press("role:button[打开 t-paused]");
    await app.waitUntil(() => asked.length === 1);
    expect(asked).toEqual(["离开后，「下载限速」里填写的内容不会保留。"]);
    expect(app.value(LIMIT)).toBe("2");

    answer("放弃");
    await app.press("role:button[打开 t-paused]");
    await until("dataset-2026-q3.tar.zst");
    expect(app.shows(LIMIT)).toBe(false);
  });

  test("后台换主机：选留下时内容还在，同意才离开", async () => {
    const { app, asked, answer, fake } = await typeLimit(TABLET);
    answer("留在「本机」");
    await app.press("role:button[换主机]");
    await app.waitUntil(() => asked.length === 1);
    expect(asked[0]).toContain("「下载限速」");
    expect(app.value(LIMIT)).toBe("2");
    expect(fake.argsOf("hosts.setCurrent")).toEqual([]);

    answer("切换");
    await app.press("role:button[换主机]");
    await app.waitFor(PAGE, { state: "gone" });
    expect(asked).toHaveLength(2);
  });

  test("没有改过、改回原值都直接离开", async () => {
    const { app, asked } = await openAsking("t-iso", (core) =>
      change(core, "t-iso", { properties: { ...PROPERTIES, downloadLimitBps: 2048 } }),
    );
    await app.press("id:task-limit");
    await app.type(LIMIT, "0");
    await app.back();
    await app.waitUntil(() => asked.length === 1);
    await app.clear(LIMIT);
    await app.type(LIMIT, "2");
    await app.back();
    await app.waitFor(PAGE, { state: "gone" });
    expect(asked).toHaveLength(1);
  });

  test("切换分段后照样问，回来时内容还在", async () => {
    const { app, asked } = await typeLimit();
    await app.press("id:task-tab-log");
    await app.waitFor(LIMIT, { state: "gone" });
    await app.back();
    await app.waitUntil(() => asked.length === 1);
    await app.press("id:task-tab-overview");
    expect(app.value(LIMIT)).toBe("2");
  });

  test("失败横幅消失：写到一半的链接挪到「下载链接」一行", async () => {
    const { app, core, asked } = await openAsking("t-failed");
    await app.press("role:button[更换链接]");
    await app.type(LINK, NEW_LINK);
    change(core, "t-failed", { status: TASK_STATUS.paused, errorMessage: "" });
    await app.waitFor("id:task-failure", { state: "gone" });
    expect(app.value(LINK)).toBe(NEW_LINK);
    await app.back();
    await app.waitUntil(() => asked.length === 1);
    expect(asked).toEqual(["离开后，「下载链接」里填写的内容不会保留。"]);
  });

  test("下载开始后不能换链接：取消就是不要了，离开时不问", async () => {
    const { app, core, asked } = await openAsking("t-paused");
    await app.press("id:task-link-edit");
    await app.type(LINK, NEW_LINK);
    change(core, "t-paused", { status: TASK_STATUS.downloading });
    await app.waitFor("id:task-link-blocked");
    await app.press("role:button[取消]");
    await app.back();
    await app.waitFor(PAGE, { state: "gone" });
    expect(asked).toEqual([]);
  });

  test("取消之后才读到的剪贴板不算没保存的内容", async () => {
    const { app, fake, asked } = await openAsking("t-paused");
    await fake.handlers["clipboard.write"]!({ text: ` ${NEW_LINK}\n` });
    await app.press("id:task-link-edit");
    await app.press("role:button[粘贴]");
    await app.waitUntil(() => app.value(LINK) === NEW_LINK);
    const release = fake.hold("clipboard.read");
    await app.press("role:button[粘贴]");
    await app.waitUntil(() => fake.argsOf("clipboard.read").length === 2);
    await app.press("role:button[取消]");
    release();
    await app.wait(100);
    await app.back();
    await app.waitFor(PAGE, { state: "gone" });
    expect(asked).toEqual([]);
  });

  test("写标签时任务下完了：标签还能改，接着写", async () => {
    const { app, core } = await openAsking("t-iso");
    await app.press("id:task-tags");
    await app.type("id:task-tags-input", "我的");
    change(core, "t-iso", { status: TASK_STATUS.completed });
    await app.waitFor("id:task-hash");
    expect(app.value("id:task-tags-input")).toBe("我的");
    await app.press("id:task-tags-editor-save");
    await app.waitUntil(() => core.task("t-iso").properties?.tags.join() === "我的");
  });

  test("任务下完了：不能再改的内容不问", async () => {
    const { app, core, asked } = await typeLimit();
    change(core, "t-iso", { status: TASK_STATUS.completed });
    await app.waitFor(LIMIT, { state: "gone" });
    await app.back();
    await app.waitFor(PAGE, { state: "gone" });
    expect(asked).toEqual([]);
  });
});

describe("保存途中离开", () => {
  /** 限速已经发给主机，还没有答复。 */
  async function saveLimit(): Promise<Asking & { release: () => void }> {
    const screen = await typeLimit();
    const release = screen.fake.hold(EDIT);
    await screen.app.press("id:task-limit-editor-save");
    await screen.app.waitUntil(() => screen.fake.argsOf(EDIT).length === 1);
    return { ...screen, release };
  }

  test("不问；断线时写明是哪个任务的哪一项，不断言没有保存", async () => {
    const { app, fake, asked, release, until, says } = await saveLimit();
    await app.back();
    await app.waitFor(PAGE, { state: "gone" });
    expect(asked).toEqual([]);
    fake.fail(EDIT, closed());
    release();
    await until(`的「下载限速」：与「本机」${LOST}`);
    expect(says("「ubuntu")).toBe(true);
  });

  test("切换分段：成功后收起，不留没保存的内容", async () => {
    const { app, core, asked, release } = await saveLimit();
    await app.press("id:task-tab-log");
    await app.waitFor(LIMIT, { state: "gone" });
    release();
    await app.waitUntil(() => core.task("t-iso").properties?.downloadLimitBps === 2048);
    await app.press("id:task-tab-overview");
    await app.waitFor("id:task-limit");
    expect(app.shows(LIMIT)).toBe(false);
    await app.back();
    await app.waitFor(PAGE, { state: "gone" });
    expect(asked).toEqual([]);
  });

  test("去改另一项：前一项保存成功后，正在写的这一项不动", async () => {
    const { app, core, release } = await saveLimit();
    await app.press("id:task-tags");
    await app.type("id:task-tags-input", "我的");
    release();
    await app.waitUntil(() => core.task("t-iso").properties?.downloadLimitBps === 2048);
    await app.wait(100);
    expect(app.value("id:task-tags-input")).toBe("我的");
  });

  test("切换分段：没有成功时提示，内容还在", async () => {
    const { app, fake, release, until } = await saveLimit();
    await app.press("id:task-tab-log");
    await app.waitFor(LIMIT, { state: "gone" });
    fake.fail(EDIT, closed());
    release();
    await until(`的「下载限速」：与「本机」${LOST}`);
    await app.press("id:task-tab-overview");
    expect(app.value(LIMIT)).toBe("2");
    expect(app.enabled("id:task-limit-editor-save")).toBe(true);
  });
});

describe("面板", () => {
  const sheets = [
    { item: "重命名", field: "id:rename-stem", typed: "-2", what: "重命名文件", save: "id:rename-save", call: RENAME, failed: "文件名" },
    { item: "下载限速", field: "id:limit-input", typed: "2", what: "下载限速", save: "id:limit-save", call: EDIT, failed: "下载限速" },
  ];

  async function openSheet({ app }: Screen, item: string, field: string): Promise<void> {
    await app.press("id:task-more");
    await app.press(`role:menuitem[${item}]`);
    await app.waitFor(field);
  }

  for (const { item, field, typed, what, save, call, failed } of sheets) {
    test(`${item}：没改直接关，改过先问`, async () => {
      const screen = await openAsking("t-paused");
      const { app, asked, answer } = screen;
      await openSheet(screen, item, field);
      await app.back();
      await app.waitFor(field, { state: "gone" });
      expect(asked).toEqual([]);

      await openSheet(screen, item, field);
      await app.type(field, typed);
      const content = app.value(field);
      await app.back();
      await app.waitUntil(() => asked.length === 1);
      expect(asked).toEqual([`离开后，「${what}」里填写的内容不会保留。`]);
      expect(app.value(field)).toBe(content);

      answer("放弃");
      await app.back();
      await app.waitFor(field, { state: "gone" });
      expect(app.shows(PAGE)).toBe(true);
    });

    test(`${item}：保存途中关掉不问，没有成功时用提示条说明`, async () => {
      const screen = await openAsking("t-paused");
      const { app, fake, asked, until } = screen;
      await openSheet(screen, item, field);
      await app.type(field, typed);
      const release = fake.hold(call);
      await app.press(save);
      await app.waitUntil(() => fake.argsOf(call).length === 1);
      fake.fail(call, closed());
      // 停在退场途中：面板还看得见，但里面的说明已经来不及读。
      app.clock!.pause();
      await app.back();
      release();
      await app.wait(100);
      expect(app.shows(field)).toBe(true);
      app.clock!.resume();
      await until(`的「${failed}」：与「本机」${LOST}`);
      expect(asked).toEqual([]);
    });
  }
});

describe("任务不在了", () => {
  const COVER = "role:header[叠在上面的页]";
  const remove = ({ core }: Screen) => core.daemon({ type: "tasksDeleted", data: { taskIds: ["t-paused"] } });

  test("写到一半时被删除：直接离开并说明，不问", async () => {
    const screen = await openAsking("t-paused");
    const { app, asked, until } = screen;
    await app.press("id:task-limit");
    await app.type(LIMIT, "2");
    remove(screen);
    await until("已从列表移除");
    await app.waitFor(PAGE, { state: "gone" });
    expect(asked).toEqual([]);
  });

  test("上面盖着别的页：只去掉自己，那一页不动", async () => {
    const screen = await openAsking("t-paused", undefined, TABLET);
    const { app, until } = screen;
    await app.press("role:button[叠一页]");
    await app.waitFor(COVER);
    remove(screen);
    await until("已从列表移除");
    expect(app.shows(COVER)).toBe(true);
    await app.back();
    await app.waitFor(COVER, { state: "gone" });
    expect(app.shows(PAGE)).toBe(false);
  });
});
