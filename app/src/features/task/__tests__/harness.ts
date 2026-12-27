// 任务详情的界面测试：真实壳层与真实 store，外壳换成内存样例。
import type { LayoutTreeNode } from "nsh/test";
import { BridgeError, type LaunchParams } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import { createFakeHost, type FakeHost } from "../../../bridge/fake/host";
import { type EditTaskParams, METHOD, TASK_STATUS, type TaskDto, type TaskEditSnapshot } from "../../../shared/protocol";
import { openFixture, type ScreenOptions, type Shell } from "../../../shell/__tests__/harness";

export interface Screen extends Shell {
  core: FakeCore;
}

export interface Questions {
  /** 问过的话。 */
  asked: string[];
  /** 之后的询问都按这个按钮。 */
  answer: (label: string) => void;
}

/** 记下离开时问的话；没有另外说明时都按「继续编辑」。 */
export function recordQuestions({ app }: Shell): Questions {
  const asked: string[] = [];
  const answer = (label: string) =>
    app.onDialog((dialog) => {
      asked.push(dialog.message ?? "");
      return label;
    });
  answer("继续编辑");
  return { asked, answer };
}

export const PROPERTIES = { downloadLimitBps: 0, userAgent: "", authRef: "", category: "", tags: [], scheduledAt: 0 };

/** 别处的修改：整份快照重新下发。 */
export function change(core: FakeCore, taskId: string, patch: Partial<TaskDto>): void {
  const { snapshot } = core;
  const tasks = snapshot.daemon.tasks.map((task) => (task.taskId === taskId ? { ...task, ...patch } : task));
  core.replace({ ...snapshot, daemon: { ...snapshot.daemon, tasks } });
}

/** 与真实主机一样按内容给版本号（r1、r2……），版本不对的修改以 `edit-conflict` 拒绝。`extra` 是任务表里没有的属性。 */
function installEditing(core: FakeCore, extra: Partial<TaskEditSnapshot>): void {
  const versions: string[] = [];
  const editInfo = ({ taskId, url, originUrl, saveDir, fileName, proxyUrl, status, properties }: TaskDto): TaskEditSnapshot => {
    const open = status !== TASK_STATUS.completed;
    const content = JSON.stringify([url, saveDir, fileName, proxyUrl, properties]);
    if (!versions.includes(content)) versions.push(content);
    return {
      taskId,
      url: originUrl || url,
      saveDir,
      fileName,
      proxyUrl,
      revision: `r${versions.indexOf(content) + 1}`,
      segments: 8,
      properties: properties ?? PROPERTIES,
      headers: { Authorization: "********" },
      cookiesConfigured: true,
      capabilities: { request: open, proxy: open, storage: true, rename: true, segments: open, schedule: open },
      ...extra,
    };
  };
  core.respond(METHOD.DAEMON_TASK_EDIT_INFO, (params) => editInfo(core.task((params as { taskId: string }).taskId)));
  core.respond(METHOD.DAEMON_TASK_EDIT, (params) => {
    const { taskId, expectedRevision, saveDir, fileName, proxyUrl, segments, headers, cookies, ...properties } = params as EditTaskParams;
    const task = core.task(taskId);
    if (expectedRevision !== editInfo(task).revision) throw new BridgeError("conflict", "edit-conflict");
    core.daemon({
      type: "taskChanged",
      data: {
        ...task,
        saveDir: saveDir ?? task.saveDir,
        fileName: fileName ?? task.fileName,
        proxyUrl: proxyUrl ?? task.proxyUrl,
        properties: { ...(task.properties ?? PROPERTIES), ...properties },
      },
    });
    return { ok: true };
  });
}

export interface TaskOptions extends ScreenOptions {
  currentId?: string;
  params?: Partial<LaunchParams>;
  /** 主机给出的属性里，任务表没有的几项。 */
  edit?: Partial<TaskEditSnapshot>;
}

/** 打开一个任务的详情。`before` 在界面启动之前安排主机。 */
export async function openTask(
  taskId: string,
  before?: (core: FakeCore, fake: FakeHost) => void,
  { currentId, params, edit = {}, ...open }: TaskOptions = {},
): Promise<Screen> {
  const fake = createFakeHost({ currentId, params });
  const core = fake.core(currentId);
  change(core, taskId, { properties: PROPERTIES });
  installEditing(core, edit);
  before?.(core, fake);
  const screen = { ...(await openFixture(fake, "./fixtures/task.tsx", { clock: {}, ...open })), core };
  await screen.app.press(`role:button[打开 ${taskId}]`);
  await screen.app.waitUntil(() => screen.app.shows("id:task-state"));
  return screen;
}

/** 左右超出窗口的内容；可横向滚动的分段条，以及画过右缘再由容器裁齐的发丝线除外。 */
export function overflowing({ app }: Shell, width: number): string[] {
  const found: string[] = [];
  const walk = (nodes: readonly LayoutTreeNode[], path: string) => {
    for (const node of nodes) {
      if (node.hidden || node.testID === "task-tabs") continue;
      const here = `${path}/${node.testID ?? node.type}`;
      const { x, width: size, height } = node.frame;
      if (size > 0 && height > 1 && (x < -0.5 || x + size > width + 0.5)) found.push(`${here} ${x}+${size}`);
      else walk(node.children, here);
    }
  };
  walk(app.layoutTree(), "");
  return found;
}
