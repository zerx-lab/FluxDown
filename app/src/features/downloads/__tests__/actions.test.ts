import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import { TASK_STATUS } from "../../../shared/protocol";
import { answer, numbered, openDownloads, openMenu, pick, type Screen, setTasks } from "./harness";

const DELETE = "daemon.task.deleteMany";
const deleted = ({ fake }: Screen) => fake.argsOf<{ taskIds: string[]; deleteFiles: boolean }>(DELETE);
const withBehavior = (value: string) => ({ params: { prefs: { "mobile.delete_behavior": value } } });

describe("复制与分享", () => {
  test("复制文件名含扩展名，不含路径（#1463）", async () => {
    const screen = await openDownloads();
    await openMenu(screen, "id:row-l:t-photo");
    await screen.app.press("复制文件名");
    await screen.until("已复制文件名");
    expect(screen.fake.argsOf("clipboard.write")).toEqual([{ text: "aurora-over-tromso.jpg" }]);
  });

  test("多选分享：一次交出全部文件；不能分享的先说明数量（#961）", async () => {
    const screen = await openDownloads();
    const dialogs = answer(screen, "分享文件");
    await pick(screen, "l:t-photo", "l:t-failed", "l:t-long");
    await screen.app.press("id:picked-shareFile");
    await screen.app.waitUntil(() => screen.fake.argsOf("files.share").length === 1);
    expect(dialogs.map(({ title }) => title)).toEqual(["分享 2 个文件？"]);
    const [shared] = screen.fake.argsOf<{ paths: string[] }>("files.share");
    expect(shared?.paths.map((path) => path.split("/").pop()?.slice(0, 7))).toEqual(["aurora-", "2026-Q3"]);
  });

  test("文件在另一台主机上：没有打开与分享文件，只能分享链接（#961）", async () => {
    const screen = await openDownloads({ currentId: "nas" });
    const menu = await openMenu(screen, "id:row-l:t-photo");
    expect(menu).toContain("分享链接");
    for (const label of ["打开文件", "分享文件", "打开所在文件夹"]) expect(menu).not.toContain(label);
  });
});

describe("删除（#1448）", () => {
  test("默认先问，选「删除任务，保留文件」后只删记录", async () => {
    const screen = await openDownloads();
    await openMenu(screen, "id:row-l:t-photo");
    await screen.app.press("删除");
    await screen.until("删除「aurora-over-tromso.jpg」？");
    expect(deleted(screen)).toEqual([]);
    await screen.app.press("删除任务，保留文件");
    await screen.app.waitFor("id:row-l:t-photo", { state: "gone" });
    expect(deleted(screen)).toEqual([{ taskIds: ["t-photo"], deleteFiles: false }]);
  });

  test("设为直接删除后，菜单写明后果并立即执行", async () => {
    const screen = await openDownloads(withBehavior("deleteFiles"));
    const menu = await openMenu(screen, "id:row-l:t-photo");
    expect(menu).toContain("删除任务和文件");
    await screen.app.press("删除任务和文件");
    await screen.app.waitFor("id:row-l:t-photo", { state: "gone" });
    expect(deleted(screen)).toEqual([{ taskIds: ["t-photo"], deleteFiles: true }]);
  });

  test("设为直接删除后，左滑到底仍先问；点露出的按钮才直接执行", async () => {
    const screen = await openDownloads(withBehavior("keepFiles"));
    await screen.app.drag("id:row-l:t-photo", { x: -330 }, { hold: 200 });
    await screen.until("删除「aurora-over-tromso.jpg」？");
    expect(deleted(screen)).toEqual([]);
    await screen.app.back();
    await screen.app.waitFor("删除任务，保留文件", { state: "gone" });
    await screen.app.drag("id:row-l:t-long", { x: -110 }, { hold: 200 });
    await screen.app.press("role:button[删除任务]");
    await screen.app.waitUntil(() => deleted(screen).length === 1);
    expect(deleted(screen)).toEqual([{ taskIds: ["t-long"], deleteFiles: false }]);
  });

  test("批量与另一台主机始终先问，写明数量与主机名", async () => {
    const screen = await openDownloads({ ...withBehavior("deleteFiles"), currentId: "nas" });
    await openMenu(screen, "id:row-l:t-photo");
    await screen.app.press("删除");
    await screen.until("将从书房 NAS 上删除。");
    await screen.app.back();
    await screen.app.waitFor("删除任务，保留文件", { state: "gone" });
    await pick(screen, "l:t-photo", "l:t-failed", "l:t-long");
    await screen.app.press("id:picked-delete");
    await screen.until("删除 3 个任务？");
    expect(deleted(screen)).toEqual([]);
    await screen.app.press("删除任务和文件");
    await screen.app.waitFor("id:picked-actions", { state: "gone" });
    expect(deleted(screen).map(({ taskIds, deleteFiles }) => [taskIds.length, deleteFiles])).toEqual([[3, true]]);
  });

  test("删除失败时任务留在列表，并说明原因", async () => {
    const screen = await openDownloads(withBehavior("keepFiles"));
    screen.fake.fail(DELETE, new BridgeError("conflict", "busy", { reason: "taskFilesInUse" }));
    await openMenu(screen, "id:row-l:t-photo");
    await screen.app.press("删除任务");
    await screen.until("文件正被其他程序占用");
    expect(screen.app.shows("id:row-l:t-photo")).toBe(true);
  });
});

describe("滑动与多选", () => {
  test("右滑执行的动作与菜单里的同名项一致（#840）", async () => {
    const screen = await openDownloads();
    for (const [key, label] of [["l:t-paused", "继续"], ["l:t-failed", "重试"], ["l:t-seed", "停止做种"], ["g:g-trip", "继续"]] as const) {
      const menu = await openMenu(screen, `id:row-${key}`);
      expect([key, menu.includes(label), menu.includes("删除")]).toEqual([key, true, true]);
      await screen.app.back();
      await screen.app.waitFor("选择", { state: "gone" });
    }
    await screen.app.drag("id:row-l:t-failed", { x: 160 }, { hold: 200 });
    await screen.app.waitFor("id:transfer-t-failed");
    expect(screen.fake.argsOf("daemon.task.resume")).toEqual([{ taskId: "t-failed" }]);
  });

  test("等自动重试的任务没有「优先下载」，主机不接受", async () => {
    const screen = await openDownloads();
    const row = "id:transfer-t-iso";
    expect((await openMenu(screen, row)).includes("优先下载")).toBe(true);
    await screen.app.back();
    await screen.app.waitFor("选择", { state: "gone" });
    screen.core.daemon(screen.core.progress("t-iso", { status: TASK_STATUS.error, errorMessage: "connection reset" }));
    await screen.until("等待重试");
    const menu = await openMenu(screen, row);
    expect([menu.includes("暂停"), menu.includes("优先下载")]).toEqual([true, false]);
  });

  test("全选包含看不见的行，一次发给主机，完成后写明数量", async () => {
    const paused = { status: 2, completedAt: "" };
    const screen = await openDownloads({
      before: (core) => setTasks(core, Array.from({ length: 200 }, (_, index) => numbered(index, index < 120 ? paused : {}))),
    });
    // 没有完成时间的排在最后，屏幕上只看得到已完成的。
    await pick(screen, "l:n-120");
    await screen.app.press("role:button[全选]");
    expect(screen.app.shows("已选 200 项")).toBe(true);
    await screen.app.press("id:picked-resume");
    await screen.until("已继续 120 个任务");
    expect(screen.fake.argsOf<{ taskIds: string[] }>("daemon.task.resumeMany").map(({ taskIds }) => taskIds.length)).toEqual([120]);
    expect(screen.app.shows("id:picked-actions")).toBe(false);
  });

  test("批量只成功一部分时写明成功数、失败数与原因", async () => {
    const screen = await openDownloads();
    const dialogs = answer(screen, "重新下载");
    // 不真的建出新任务：新行的动画比提示停留得久，等界面静止时提示已经消失。
    screen.core.respond("session.redownloadTask", () => ({ taskId: "t-photo" }));
    screen.fake.fail("session.redownloadTask", new BridgeError("conflict", "busy", { reason: "taskRestartTimeout" }), 1);
    await pick(screen, "l:t-photo", "l:t-failed", "l:t-missing");
    await screen.app.press("id:picked-more");
    await screen.app.press("重新下载");
    await screen.until("2 个已完成，1 个失败：上一次下载未能及时停止");
    expect(dialogs.map(({ title }) => title)).toEqual(["重新下载 3 个任务？"]);
  });

  test("任务组按全部成员选中；任务被别处删掉后数量随之减少", async () => {
    const screen = await openDownloads();
    await pick(screen, "g:g-trip", "l:t-photo");
    expect(screen.app.shows("已选 4 项")).toBe(true);
    screen.core.daemon({ type: "tasksDeleted", data: { taskIds: ["t-group-1", "t-photo"] } });
    await screen.until("已选 2 项");
    screen.core.daemon({ type: "tasksDeleted", data: { taskIds: ["t-group-2", "t-group-3"] } });
    await screen.app.waitFor("id:picked-actions", { state: "gone" });
  });
});
