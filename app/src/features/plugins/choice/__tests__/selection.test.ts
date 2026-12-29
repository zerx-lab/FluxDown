// 插件带来的选择请求：清晰度 / 来源与多个插件择一。
import { describe, expect, test } from "nsh/test";
import { sampleTask } from "../../../../bridge/fake/samples";
import type { SelectionRequestDto } from "../../../../shared/protocol";
import { openShell, type Shell } from "../../../../shell/__tests__/harness";

const RESOLVE = "daemon.selection.resolve";
const CONFIRM = "id:selection-confirm";

const answers = ({ fake }: Shell) => fake.argsOf<unknown>(RESOLVE);

async function pending(request: SelectionRequestDto): Promise<Shell> {
  const shell = await openShell();
  const core = shell.fake.core();
  core.daemon({ type: "taskChanged", data: sampleTask({ taskId: request.taskId }) });
  core.daemon({ type: "selectionPending", data: request });
  await shell.app.waitFor(CONFIRM);
  return shell;
}

const variant = (): SelectionRequestDto => ({
  requestId: "v",
  taskId: "task-v",
  kind: {
    type: "variant",
    options: [
      { index: 0, label: "高清", container: "mp4", bandwidth: 0, width: 1920, height: 1080, totalBytes: 2048 },
      { index: 1, label: "音频", container: "m4a", bandwidth: 0, width: 0, height: 0, totalBytes: 0 },
    ],
  },
  defaultChoice: { kind: "variant", index: 0 },
  deadlineUnixMs: Date.now() + 60_000,
});

const plugin = (): SelectionRequestDto => ({
  requestId: "p",
  taskId: "task-p",
  kind: {
    type: "plugin",
    site: "video.example",
    url: "https://video.example/1",
    candidates: [
      { identity: "a@one", name: "插件甲", version: "1.0.0", description: "" },
      { identity: "b@two", name: "插件乙", version: "2.0.0", description: "" },
    ],
  },
  defaultChoice: { kind: "plugin", identity: "a@one", remember: false },
  deadlineUnixMs: Date.now() + 60_000,
});

describe("清晰度 / 来源", () => {
  test("默认项先选好，换一个后按所选的提交", async () => {
    const shell = await pending(variant());
    expect(shell.says("下载高清")).toBe(true);
    await shell.app.press("id:variant-1");
    await shell.app.press(CONFIRM);
    await shell.app.waitFor(CONFIRM, { state: "gone" });
    expect(answers(shell)).toEqual([{ requestId: "v", outcome: { kind: "variant", index: 1 } }]);
  });
});

describe("多个插件", () => {
  test("记住给这个网站时带上 remember", async () => {
    const shell = await pending(plugin());
    await shell.app.press("id:plugin-choice-b@two");
    await shell.app.press("id:plugin-choice-remember");
    await shell.app.press(CONFIRM);
    await shell.app.waitFor(CONFIRM, { state: "gone" });
    expect(answers(shell)).toEqual([{ requestId: "p", outcome: { kind: "plugin", identity: "b@two", remember: true } }]);
  });

  test("取消答复 cancelled 并说明任务保持暂停", async () => {
    const shell = await pending(plugin());
    await shell.app.press("id:selection-cancel");
    await shell.until("任务保持暂停");
    expect(answers(shell)).toEqual([{ requestId: "p", outcome: { kind: "cancelled" } }]);
  });

  test("另一端已答复时关闭并说明", async () => {
    const shell = await pending(plugin());
    shell.fake.core().daemon({ type: "selectionResolved", data: { requestId: "p" } });
    await shell.until("已在其他设备上完成选择");
    await shell.app.waitFor(CONFIRM, { state: "gone" });
    expect(answers(shell)).toEqual([]);
  });
});
