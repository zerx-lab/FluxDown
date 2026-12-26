// P2P 任务分段的界面测试：打开样例种子任务的某一段。
import type { FakeCore } from "../../../bridge/fake/core";
import type { FakeHost } from "../../../bridge/fake/host";
import { TASK_STATUS, type TaskDto } from "../../../shared/protocol";
import { openScreen, type Screen, type StartOptions } from "../../group/__tests__/harness";

/** 还在下载的种子；样例里的已经下完，正在做种。 */
export const downloading = { status: TASK_STATUS.downloading, seedingStatus: 0, completedAt: "", downloadedBytes: 1024 };

export function patchTask(core: FakeCore, patch: Partial<TaskDto>): void {
  const { snapshot } = core;
  core.replace({
    ...snapshot,
    daemon: {
      ...snapshot.daemon,
      tasks: snapshot.daemon.tasks.map((task) => (task.taskId === "t-seed" ? { ...task, ...patch } : task)),
    },
  });
}

/** `before` 在应用启动前执行；外壳的应答只有在这时改才有效。 */
export async function openSection(
  title: string,
  before?: (core: FakeCore, fake: FakeHost) => void,
  options?: StartOptions,
): Promise<Screen> {
  const screen = await openScreen("./fixtures/task.tsx", before, options);
  await screen.app.press("role:button[打开任务]");
  await screen.app.waitUntil(() => screen.app.shows(`role:button[分段 ${title}]`));
  await screen.app.press(`role:button[分段 ${title}]`);
  return screen;
}
