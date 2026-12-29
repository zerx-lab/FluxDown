import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import { TASK_STATUS } from "../../../shared/protocol";
import { answer, MANUAL, numbered, openDownloads, openMenu, type Screen, setTasks } from "./harness";

const DELETE = "daemon.task.deleteMany";
const deleted = ({ fake }: Screen) => fake.argsOf<{ taskIds: string[]; deleteFiles: boolean }>(DELETE);
const withBehavior = (value: string) => ({ params: { prefs: { "mobile.delete_behavior": value } } });

/** 从第一行的菜单进入多选，再依次点选其余的行。 */
async function pick({ app, ...screen }: Screen, first: string, ...rest: string[]): Promise<void> {
  await openMenu({ app, ...screen }, first);
  await app.press("选择");
  await app.waitFor("id:picked-actions");
  for (const key of rest) await app.press(`id:pick-${key}`);
}

describe("换筛选", () => {
  test("看不见的不再选中，批量删除只带上屏幕上的", async () => {
    const screen = await openDownloads();
    const { app } = screen;
    await pick(screen, "id:row-l:t-photo", "l:t-long");
    await app.press("id:status-failed");
    await screen.until("已选 0 项");
    await app.press("id:pick-l:t-failed");
    await app.press("id:picked-delete");
    await screen.until("删除「update-3.2.bin」？");
    await app.press("删除任务和文件");
    await app.waitUntil(() => deleted(screen).length === 1);
    expect(deleted(screen)).toEqual([{ taskIds: ["t-failed"], deleteFiles: true }]);
  });

  test("任务很多、新列表分段整理时，换上来后同样只剩看得见的", async () => {
    const screen = await openDownloads({
      before: (core) =>
        setTasks(core, Array.from({ length: 3000 }, (_, index) => numbered(index, index % 2 === 0 ? {} : { status: TASK_STATUS.error }))),
    });
    await pick(screen, "id:row-l:n-0");
    await screen.app.press("role:button[全选]");
    expect(screen.app.shows("已选 3000 项")).toBe(true);
    await screen.app.press("id:status-failed");
    await screen.until("已选 1500 项");
    expect(screen.app.shows("id:row-l:n-0")).toBe(false);
  });

  test("传输面板里的任务一直看得见，仍然选中", async () => {
    const screen = await openDownloads();
    await pick(screen, "id:transfer-t-iso", "l:t-photo");
    await screen.app.press("id:status-failed");
    await screen.until("已选 1 项");
    await screen.app.press("id:picked-pause");
    await screen.app.waitUntil(() => screen.fake.argsOf("daemon.task.pause").length === 1);
    expect(screen.fake.argsOf("daemon.task.pause")).toEqual([{ taskId: "t-iso" }]);
  });
});

describe("删除前先问", () => {
  test("操作条上的删除：只选中一个、设置了免确认也先问", async () => {
    const screen = await openDownloads(withBehavior("deleteFiles"));
    await pick(screen, "id:row-l:t-photo");
    expect(screen.app.accessibility("id:picked-delete")?.label).toBe("删除");
    await screen.app.press("id:picked-delete");
    await screen.until("删除「aurora-over-tromso.jpg」？");
    expect(deleted(screen)).toEqual([]);
  });

  test("设为保留文件：没下载完的先问，并写明半成品会清理", async () => {
    const screen = await openDownloads(withBehavior("keepFiles"));
    const menu = await openMenu(screen, "id:row-l:t-paused");
    expect(menu).not.toContain("删除任务");
    await screen.app.press("删除");
    await screen.until("删除「dataset-2026-q3.tar.zst」？");
    expect(deleted(screen)).toEqual([]);
    expect(screen.says("文件留在原来的位置")).toBe(false);
  });

  test("设为保留文件：已完成的直接执行，并说明文件还在", async () => {
    const screen = await openDownloads(withBehavior("keepFiles"));
    await openMenu(screen, "id:row-l:t-photo");
    await screen.app.press("删除任务");
    await screen.until("已删除任务，文件已保留");
    expect(deleted(screen)).toEqual([{ taskIds: ["t-photo"], deleteFiles: false }]);
  });

  test("面板开着时换主机：面板关闭，不向新主机发删除", async () => {
    const screen = await openDownloads({ currentId: "nas" });
    await openMenu(screen, "id:row-l:t-photo");
    await screen.app.press("删除");
    await screen.until("将从书房 NAS 上删除。");
    await screen.app.host.send("test.switchHost", "local");
    await screen.app.waitFor("删除任务，保留文件", { state: "gone" });
    expect(deleted(screen)).toEqual([]);
  });

  const NAMES = {
    拉丁: `${"Quarterly-report_".repeat(15).slice(0, 246)}.pdf`,
    大写与数字: `${"WM2026".repeat(41)}.iso`,
    带空格: `${"annual summary of ".repeat(14).slice(0, 246)}.doc`,
    中文: `${"年度发布会完整录像".repeat(28).slice(0, 246)}.mp4`,
  };
  for (const [kind, fileName] of Object.entries(NAMES)) {
    for (const height of [480, 640]) {
      test(`320 × ${height}、字号 1.6：250 字符的${kind}文件名不挤走删除选项（#1448）`, async () => {
        const screen = await openDownloads({
          open: { width: 320, height, fontScale: 1.6 },
          before: (core) => setTasks(core, [numbered(0, { fileName })]),
        });
        const { app } = screen;
        expect(fileName.length).toBe(250);
        await pick(screen, "id:row-l:n-0");
        await app.press("id:picked-delete");
        await app.waitFor("id:delete-tasks");
        const title = app.texts().find((text) => text.startsWith("删除「") && text.includes("…"))!;
        expect(title.endsWith(`${fileName.slice(-4)}」？`)).toBe(true);
        expect(app.layout(`text:${title}`)!.height).toBeLessThanOrEqual(3 * 26 * 1.6 + 1);
        const keep = app.layout("role:button[删除任务，保留文件]")!;
        expect(keep.y + 48).toBeLessThanOrEqual(height);
        await app.press("role:button[删除任务和文件]");
        await app.waitUntil(() => deleted(screen).length === 1);
        expect(deleted(screen)).toEqual([{ taskIds: ["n-0"], deleteFiles: true }]);
      });
    }
  }
});

describe("做完动作后的多选", () => {
  const paused = (index: number) => numbered(index, { status: TASK_STATUS.paused, completedAt: "" });

  test("取消确认时保留全部选中项", async () => {
    const screen = await openDownloads({
      before: (core) => setTasks(core, [numbered(0, { status: TASK_STATUS.paused, requestMethod: "POST" }), paused(1), numbered(2)]),
    });
    const dialogs = answer(screen, "取消");
    await pick(screen, "id:row-l:n-0", "l:n-1", "l:n-2");
    await screen.app.press("id:picked-resume");
    await screen.app.waitUntil(() => dialogs.length === 1);
    await screen.app.wait(500);
    expect(screen.app.shows("已选 3 项")).toBe(true);
  });

  /** 主机只停下了 `t-iso`，随后报告失败。 */
  const pauseOnlyIso = (core: FakeCore) =>
    core.respond("daemon.task.pauseMany", () => {
      core.daemon({ type: "taskChanged", data: { ...core.task("t-iso"), status: TASK_STATUS.paused } });
      throw new BridgeError("conflict", "busy", { reason: "taskRestartTimeout" });
    });

  test("部分失败时只留下仍在下载的", async () => {
    // 时间由测试推进：点按会等流线动画停下，期间主机的推送送不进来。
    const screen = await openDownloads({ ...MANUAL, before: pauseOnlyIso });
    await pick(screen, "id:transfer-t-iso", "l:t-stream", "l:t-photo");
    await screen.app.press("id:picked-pause");
    await screen.app.clock?.runFor(1000);
    await screen.until("已选 1 项");
    await screen.app.press("id:picked-pause");
    await screen.app.waitUntil(() => screen.fake.argsOf("daemon.task.pause").length === 1);
    expect(screen.fake.argsOf("daemon.task.pause")).toEqual([{ taskId: "t-stream" }]);
    await screen.app.waitFor("id:picked-actions", { state: "gone" });
  });

  test("命令返回前退出又重新多选：新的多选不受影响", async () => {
    const screen = await openDownloads();
    const { app, fake } = screen;
    const release = fake.hold("daemon.task.pause");
    await pick(screen, "id:transfer-t-iso");
    await app.press("id:picked-pause");
    await app.back();
    await app.waitFor("id:picked-actions", { state: "gone" });
    await pick(screen, "id:row-l:t-photo");
    release();
    await screen.until("已暂停");
    expect(app.shows("已选 1 项")).toBe(true);
  });
});

test("菜单开着时那一行离开列表：之后完成的任务照常落进历史", async () => {
  const downloading = (index: number) => numbered(index, { status: TASK_STATUS.downloading, totalBytes: 1e12, completedAt: "" });
  const pending = numbered(1, { status: TASK_STATUS.pending, completedAt: "" });
  const screen = await openDownloads({ ...MANUAL, before: (core) => setTasks(core, [downloading(0), pending]) });
  const { app, core } = screen;
  await app.clock?.runFor(5000);
  await openMenu(screen, "id:row-l:n-1");
  core.daemon({ type: "taskChanged", data: { ...pending, status: TASK_STATUS.downloading, totalBytes: 1e12 } });
  await app.clock?.runFor(3000);
  expect(app.shows("id:transfer-n-1")).toBe(true);
  core.speeds.set("n-0", Number.MAX_SAFE_INTEGER);
  core.advance(1000);
  await app.clock?.runFor(8000);
  expect([app.shows("id:transfer-n-0"), app.shows("id:row-l:n-0")]).toEqual([false, true]);
});

describe("筛选的对象被删除", () => {
  const setQueues = (core: FakeCore, ...ids: string[]) =>
    core.daemon({
      type: "engine",
      data: {
        type: "queuesChanged",
        queues: ids.map((queueId) => ({ ...core.snapshot.daemon.queues[0]!, queueId, name: queueId })),
      },
    });
  async function byQueue(): Promise<Screen> {
    const screen = await openDownloads({ before: (core) => setQueues(core, "q-night", "q-other") });
    await screen.app.press("id:open-filters");
    await screen.app.press("id:queue-q-night");
    await screen.app.back();
    await screen.app.waitFor("筛选与排序", { state: "gone" });
    expect([screen.app.shows("id:condition-queueId"), screen.app.shows("id:row-l:t-photo")]).toEqual([true, false]);
    return screen;
  }

  test("队列：条件自动去掉，列表恢复", async () => {
    const { app, core } = await byQueue();
    setQueues(core, "q-other");
    await app.waitFor("id:condition-queueId", { state: "gone" });
    await app.waitFor("id:row-l:t-photo");
  });

  test("分类：条件自动去掉", async () => {
    const { app, core } = await openDownloads();
    const save = (...ids: string[]) => {
      const { revision, values } = core.snapshot.preferences;
      const categories = ids.map((id, position) => ({ id, name: id, icon: "file", filterType: "extensions", extensions: ["jpg"], position }));
      core.push({
        type: "preferencesChanged",
        data: { revision: revision + 1, values: { ...values, custom_categories: JSON.stringify(categories) } },
      });
    };
    save("c-photo", "c-other");
    await app.press("id:open-filters");
    await app.press("id:category-c-photo");
    await app.back();
    await app.waitFor("筛选与排序", { state: "gone" });
    expect(app.shows("id:condition-category")).toBe(true);
    save("c-other");
    await app.waitFor("id:condition-category", { state: "gone" });
  });

  test("主机的数据还没到齐时，空的队列名单不算删除", async () => {
    const { app, core } = await byQueue();
    const full = core.snapshot;
    core.replace({ ...full, daemonConnected: false, daemon: { ...full.daemon, queues: [] } });
    await app.wait(300);
    expect(app.shows("id:condition-queueId")).toBe(true);
    core.replace(full);
    await app.wait(300);
    expect([app.shows("id:condition-queueId"), app.shows("id:row-l:t-photo")]).toEqual([true, false]);
  });
});
