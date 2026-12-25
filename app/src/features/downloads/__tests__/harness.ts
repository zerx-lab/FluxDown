// 下载标签的界面测试：真实壳层与真实 store，外壳换成内存样例。
import type { Dialog, LayoutTreeNode } from "nsh/test";
import type { FakeCore } from "../../../bridge/fake/core";
import { createFakeHost, type FakeHostOverrides } from "../../../bridge/fake/host";
import { sampleTask } from "../../../bridge/fake/samples";
import type { TaskDto } from "../../../shared/protocol";
import { TASK_STATUS } from "../../../shared/protocol";
import { openFixture, type ScreenOptions, type Shell } from "../../../shell/__tests__/harness";

export interface Screen extends Shell {
  core: FakeCore;
}

interface Options extends FakeHostOverrides {
  open?: ScreenOptions;
  /** 界面启动之前先安排这台主机的任务。 */
  before?: (core: FakeCore) => void;
}

export async function openDownloads({ open, before, ...overrides }: Options = {}): Promise<Screen> {
  const fake = createFakeHost(overrides);
  const core = fake.core(overrides.currentId);
  before?.(core);
  const shell = await openFixture(fake, "./fixtures/downloads.tsx", open);
  await shell.app.waitFor("id:status-bar");
  return { ...shell, core };
}

/** 时间由测试推进：`app.clock.runFor(ms)`。 */
export const MANUAL: Options = (() => {
  const now = new Date(2026, 11, 24, 15, 0, 0).getTime();
  return { now, open: { clock: { time: now } } };
})();

/** 换掉主机上的全部任务。 */
export function setTasks(core: FakeCore, tasks: TaskDto[]): void {
  core.replace({ ...core.snapshot, daemon: { ...core.snapshot.daemon, tasks, groups: [], taskRuntime: {} } });
}

/** `index` 越小越新；默认已完成。 */
export function numbered(index: number, patch: Partial<TaskDto> = {}): TaskDto {
  const at = String(Math.floor(Date.now() / 1000) - 60 - index);
  return {
    ...sampleTask({ taskId: `n-${index}` }),
    fileName: `文件-${index}.bin`,
    status: TASK_STATUS.completed,
    downloadedBytes: 1024,
    totalBytes: 1024,
    createdAt: at,
    completedAt: at,
    ...patch,
  };
}

/** 确认框一出现就按 `button`（`null` 为取消），返回出现过的确认框。 */
export function answer({ app }: Shell, button: string | null): Dialog[] {
  const dialogs: Dialog[] = [];
  app.onDialog((dialog) => {
    dialogs.push(dialog);
    return button;
  });
  return dialogs;
}

/** 长按一行，返回菜单里的文字。 */
export async function openMenu({ app }: Shell, row: string): Promise<string[]> {
  const before = app.texts().length;
  await app.longPress(row);
  await app.waitFor("选择");
  return app.texts().slice(before);
}

/** 打开第一行的菜单进入多选，再依次点选其余的行；都用行的 key。 */
export async function pick(screen: Shell, first: string, ...rest: string[]): Promise<void> {
  await openMenu(screen, `id:row-${first}`);
  await screen.app.press("选择");
  await screen.app.waitFor("id:picked-actions");
  for (const key of rest) await screen.app.press(`id:pick-${key}`);
}

/** 左右超出窗口的内容；可横向滚动的状态筛选条，以及画过右缘再由容器裁齐的发丝线除外。 */
export function overflowing({ app }: Shell, width: number): string[] {
  const found: string[] = [];
  const walk = (nodes: readonly LayoutTreeNode[], path: string) => {
    for (const node of nodes) {
      if (node.hidden || node.testID === "status-bar") continue;
      const here = `${path}/${node.testID ?? node.type}`;
      const { x, width: size, height } = node.frame;
      if (size > 0 && height > 1 && (x < -0.5 || x + size > width + 0.5)) found.push(`${here} ${x}+${size}`);
      else walk(node.children, here);
    }
  };
  walk(app.layoutTree(), "");
  return found;
}
