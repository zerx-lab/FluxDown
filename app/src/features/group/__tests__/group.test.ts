import { describe, expect, test } from "nsh/test";
import type { FakeCore } from "../../../bridge/fake/core";
import { METHOD, TASK_STATUS, type TaskDto } from "../../../shared/protocol";
import type { ScreenOptions } from "../../../shell/__tests__/harness";
import { openScreen, type Screen } from "./harness";

const OK = { ok: true };

function setMembers(core: FakeCore, patch: (task: TaskDto) => TaskDto): void {
  const { snapshot } = core;
  core.replace({
    ...snapshot,
    daemon: {
      ...snapshot.daemon,
      tasks: snapshot.daemon.tasks.map((task) => (task.groupId === "g-trip" ? patch(task) : task)),
    },
  });
}

function removeGroup(core: FakeCore): void {
  const { snapshot } = core;
  core.replace({
    ...snapshot,
    daemon: {
      ...snapshot.daemon,
      groups: snapshot.daemon.groups.filter((group) => group.groupId !== "g-trip"),
      tasks: snapshot.daemon.tasks.filter((task) => task.groupId !== "g-trip"),
    },
  });
}

async function openGroup(before?: (core: FakeCore) => void, options?: ScreenOptions): Promise<Screen> {
  const screen = await openScreen("./fixtures/group.tsx", before, options);
  await screen.app.press("role:button[打开组]");
  await screen.app.waitUntil(() => screen.app.shows("role:header[旅行照片]"));
  return screen;
}

describe("任务组", () => {
  test("显示总进度，点成员进任务详情", async () => {
    const { app, until } = await openGroup();
    await until("3 个文件，已完成 2 个");
    await app.press("id:member-t-group-3");
    await app.waitUntil(() => app.shows("role:header[任务 t-group-3]"));
  });

  test("继续整组", async () => {
    const { app, fake } = await openGroup((core) => core.respond(METHOD.DAEMON_GROUP_RESUME, () => OK));
    await app.press("role:button[全部恢复]");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_GROUP_RESUME).length === 1);
    expect(fake.argsOf(METHOD.DAEMON_GROUP_RESUME)).toEqual([{ groupId: "g-trip" }]);
  });

  test("成员出错、等自动重试时进度还在，下面的行不移位", async () => {
    const half = { status: TASK_STATUS.downloading, downloadedBytes: 512, totalBytes: 1024, completedAt: "" };
    const { app, core, until } = await openGroup((host) =>
      setMembers(host, (task) => (task.taskId === "t-group-1" ? { ...task, ...half } : task)),
    );
    const below = () => app.layout("id:member-t-group-2")?.y;
    const before = below();
    core.daemon(core.progress("t-group-1", { status: TASK_STATUS.error, errorMessage: "connection reset" }));
    await until("等待重试");
    expect(below()).toBe(before);
  });

  test("只重试能重试的失败成员，其余说明原因", async () => {
    const { app, fake, until } = await openGroup((core) =>
      setMembers(core, (task) => ({
        ...task,
        status: TASK_STATUS.error,
        errorMessage: "HTTP 403 Forbidden",
        url: task.taskId === "t-group-1" ? "blob:https://example.com/1" : task.url,
      })),
    );
    await until("其中 1 个不能在这里重试");
    await app.press("role:button[重试失败项]");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_RESUME_MANY).length === 1);
    expect(fake.argsOf<{ taskIds: string[] }>(METHOD.DAEMON_TASK_RESUME_MANY)[0]?.taskIds).toEqual([
      "t-group-2",
      "t-group-3",
    ]);
  });

  test("全部恢复里有表单提交的下载：先确认再逐个重发，不悄悄略过", async () => {
    const { app, fake } = await openGroup((core) =>
      setMembers(core, (task) => ({
        ...task,
        status: TASK_STATUS.paused,
        completedAt: "",
        requestMethod: task.taskId === "t-group-1" ? "POST" : "",
      })),
    );
    app.onDialog(() => "仍要重试");
    await app.press("role:button[全部恢复]");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_RESUME).length === 1);
    expect(fake.argsOf(METHOD.DAEMON_TASK_RESUME)).toEqual([{ taskId: "t-group-1" }]);
    expect(fake.argsOf<{ taskIds: string[] }>(METHOD.DAEMON_TASK_RESUME_MANY)[0]?.taskIds).toEqual(["t-group-2", "t-group-3"]);
    expect(fake.argsOf(METHOD.DAEMON_GROUP_RESUME)).toHaveLength(0);
  });

  test("切换主机完成时删除确认随旧主机关闭，请求不会发给新主机", async () => {
    const { app, fake } = await openScreen("./fixtures/group.tsx");
    const connect = fake.hold("session.open");
    await app.press("role:button[换主机]");
    await app.press("role:button[打开组]");
    await app.press("role:button[更多操作]");
    await app.waitUntil(() => app.shows("text:删除组"));
    await app.press("text:删除组");
    await app.waitUntil(() => app.shows("text:删除任务和文件"));
    connect();
    await app.waitUntil(() => !app.shows("text:删除任务和文件"), { timeout: 5000 });
    expect(fake.argsOf(METHOD.DAEMON_GROUP_DELETE)).toHaveLength(0);
  });

  test("删除失败时留在面板里，成功后离开组页", async () => {
    let refuse = true;
    const { app, fake, until } = await openGroup((core) =>
      core.respond(METHOD.DAEMON_GROUP_DELETE, () => {
        if (refuse) throw new Error("disk busy");
        return OK;
      }),
    );
    await app.press("role:button[更多操作]");
    await app.waitUntil(() => app.shows("text:删除组"));
    await app.press("text:删除组");
    await until("3 个任务");
    await app.press("text:删除任务和文件");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_GROUP_DELETE).length === 1);
    expect(app.shows("text:删除任务和文件")).toBe(true);
    refuse = false;
    await app.press("text:删除任务和文件");
    await app.waitUntil(() => app.shows("role:button[打开组]"));
    expect(fake.argsOf(METHOD.DAEMON_GROUP_DELETE)[1]).toEqual({ groupId: "g-trip", deleteFiles: true });
  });

  test("从任务详情进来删组：退回详情，推送先到也不说成别处删除", async () => {
    const { app, core, fake, says } = await openScreen("./fixtures/group.tsx");
    await app.press("role:button[打开成员]");
    await app.waitUntil(() => app.shows("role:button[所属任务组]"));
    await app.press("role:button[所属任务组]");
    await app.waitUntil(() => app.shows("role:header[旅行照片]"));
    let finish = () => {};
    core.respond(METHOD.DAEMON_GROUP_DELETE, () => new Promise((resolve) => (finish = () => resolve(OK))));
    await app.press("role:button[更多操作]");
    await app.waitUntil(() => app.shows("text:删除组"));
    await app.press("text:删除组");
    await app.waitUntil(() => app.shows("text:删除任务和文件"));
    await app.press("text:删除任务和文件");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_GROUP_DELETE).length === 1);
    removeGroup(core);
    await app.waitUntil(() => !says("IMG_0412.jpg"));
    expect(says("这个任务组已经不在了")).toBe(false);
    finish();
    await app.waitUntil(() => app.shows("role:button[所属任务组]"));
    expect(says("这个任务组已经不在了")).toBe(false);
  });

  test("别处删除的组留在原页说明", async () => {
    const { core, until } = await openGroup();
    removeGroup(core);
    await until("这个任务组已经不在了");
  });

  test("换主机后离开组页，即使那台主机上有同编号的组", async () => {
    const { app } = await openGroup(undefined, { width: 1024, height: 768 });
    await app.press("role:button[换主机]");
    await app.waitUntil(() => !app.shows("role:header[旅行照片]"), { timeout: 5000 });
  });

  test("有成员大小未知时按完成个数算进度", async () => {
    const { until, says } = await openGroup((core) =>
      setMembers(core, (task) =>
        task.taskId === "t-group-1"
          ? { ...task, status: TASK_STATUS.completed, totalBytes: 1024, downloadedBytes: 1024 }
          : { ...task, status: TASK_STATUS.paused, totalBytes: 0, downloadedBytes: 0 },
      ),
    );
    await until("3 个文件，已完成 1 个");
    expect(says("33")).toBe(true);
    expect(says("100")).toBe(false);
  });

  test("失败成员写归类后的原因，不写主机的英文原文", async () => {
    const { until, says } = await openGroup((core) =>
      setMembers(core, (task) => ({ ...task, status: TASK_STATUS.error, errorMessage: "HTTP 403 Forbidden" })),
    );
    await until("服务器拒绝了请求（403）");
    expect(says("Forbidden")).toBe(false);
  });

  test("断线时整组动作不可用，成员仍在", async () => {
    const { app, core } = await openGroup();
    core.disconnect();
    await app.waitUntil(() => !app.enabled("role:button[全部恢复]"));
    expect(app.shows("id:member-t-group-1")).toBe(true);
  });

  test("数千成员只创建看得见的行", async () => {
    const { app, until } = await openGroup((core) => {
      const { snapshot } = core;
      const sample = core.task("t-group-3");
      const extra = Array.from({ length: 3000 }, (_, index) => ({ ...sample, taskId: `big-${index}`, fileName: `${index}.jpg` }));
      core.replace({ ...snapshot, daemon: { ...snapshot.daemon, tasks: [...snapshot.daemon.tasks, ...extra] } });
    });
    await until("3003 个文件");
    expect(app.texts().filter((text) => text.endsWith(".jpg")).length).toBeLessThan(60);
  });
});
