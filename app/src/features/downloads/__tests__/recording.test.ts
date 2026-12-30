import { expect, test } from "nsh/test";
import { sampleRuntime } from "../../../bridge/fake/samples";
import { METHOD, TASK_STATUS } from "../../../shared/protocol";
import { numbered, openDownloads, openMenu, setTasks } from "./harness";

test("live runtime evidence labels pause as stop and save", async () => {
  const screen = await openDownloads({ before: (core) => {
    const task = numbered(0, { status: TASK_STATUS.downloading, completedAt: "", totalBytes: 0, recordFlv: true });
    setTasks(core, [task]);
    const runtime = { ...sampleRuntime(task.taskId, task.downloadedBytes, 0, core.now, 1), recording: "flv" };
    core.replace({ ...core.snapshot, daemon: { ...core.snapshot.daemon, taskRuntime: { [task.taskId]: runtime } } });
  }});
  const menu = await openMenu(screen, "id:transfer-n-0");
  expect(menu).toContain("停止并保存录制");
  await screen.app.press("停止并保存录制");
  await screen.app.waitUntil(() => screen.fake.argsOf(METHOD.DAEMON_TASK_PAUSE).length === 1);
  expect(screen.fake.argsOf(METHOD.DAEMON_TASK_PAUSE)).toEqual([{ taskId: "n-0" }]);
});

test("a completed FLV recording cannot be replayed as an ordinary download", async () => {
  const screen = await openDownloads({ before: (core) => setTasks(core, [numbered(0, { recordFlv: true })]) });
  const menu = await openMenu(screen, "id:row-l:n-0");
  expect(menu).not.toContain("重新下载");
});

for (const recordFlv of [true, false]) {
  test(recordFlv ? "an unfinished recording offers no limit or rename" : "an ordinary download keeps limit and rename", async () => {
    const screen = await openDownloads({ before: (core) => setTasks(core, [
      numbered(0, { status: TASK_STATUS.downloading, completedAt: "", totalBytes: 0, recordFlv }),
    ]) });
    const menu = await openMenu(screen, "id:transfer-n-0");
    expect([menu.includes("下载限速"), menu.includes("重命名")]).toEqual([!recordFlv, !recordFlv]);
  });
}
