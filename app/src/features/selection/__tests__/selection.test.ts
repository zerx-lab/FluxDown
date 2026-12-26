import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge/error";
import { sampleSelection, sampleTask } from "../../../bridge/fake/samples";
import type { FileExistsAction, SelectionRequestDto } from "../../../shared/protocol";
import { openShell, type Shell } from "../../../shell/__tests__/harness";

const RESOLVE = "daemon.selection.resolve";
const CONFIRM = "id:selection-confirm";

const answers = ({ fake }: Shell) => fake.argsOf<unknown>(RESOLVE);

async function pending(...requests: SelectionRequestDto[]): Promise<Shell> {
  const shell = await openShell();
  const core = shell.fake.core();
  for (const { taskId } of requests) core.daemon({ type: "taskChanged", data: sampleTask({ taskId }) });
  core.daemon(...requests.map((data) => ({ type: "selectionPending" as const, data })));
  await shell.app.waitFor(CONFIRM);
  return shell;
}

const conflict = (id: string, actions: FileExistsAction[] = ["rename", "overwrite", "skip"]): SelectionRequestDto => ({
  requestId: id,
  taskId: `task-${id}`,
  kind: {
    type: "fileExists",
    fileName: `${id}.zip`,
    saveDir: "/d",
    existingSize: 2048,
    incomingSize: 2048,
    renamePreview: `${id} (1).zip`,
    actions,
  },
  defaultChoice: { kind: "fileExists", action: "rename" },
  deadlineUnixMs: Date.now() + 60_000,
});

describe("画质", () => {
  test("默认项先选好，换一个后按所选的提交，只发一次", async () => {
    const shell = await pending(sampleSelection("甲"));
    const { app, fake, says } = shell;
    expect(says("下载 1080p")).toBe(true);
    await app.press("id:quality-1");
    expect(says("下载 720p")).toBe(true);
    // 主机收下答复，但请求还没移出快照。
    fake.core().respond(RESOLVE, () => ({ ok: true }));
    await app.press(CONFIRM);
    expect(app.enabled(CONFIRM)).toBe(false);
    fake.core().daemon({ type: "selectionResolved", data: { requestId: "sel-甲" } });
    await app.waitFor(CONFIRM, { state: "gone" });
    expect(answers(shell)).toEqual([{ requestId: "sel-甲", outcome: { kind: "hls", index: 1 } }]);
  });

  test("划走不答复，找回后还能选", async () => {
    const shell = await pending(sampleSelection("甲"));
    const { app } = shell;
    await app.back();
    await app.waitFor(CONFIRM, { state: "gone" });
    expect(answers(shell)).toEqual([]);
    await app.press("找回选择");
    await app.waitFor(CONFIRM);
  });

  test("别处答复后关闭并说明", async () => {
    const shell = await pending(sampleSelection("甲"));
    shell.fake.core().daemon({ type: "selectionResolved", data: { requestId: "sel-甲" } });
    await shell.until("已在其他设备上完成选择");
    expect(answers(shell)).toEqual([]);
  });

  test("提交时才知道别处已答复，说明所选的没有生效", async () => {
    const { app, fake, until } = await pending(sampleSelection("甲"));
    fake.fail(RESOLVE, new BridgeError("conflict", "resolved"));
    await app.press("id:quality-1");
    await app.press(CONFIRM);
    fake.core().daemon({ type: "selectionResolved", data: { requestId: "sel-甲" } });
    await until("已在其他设备上完成选择");
  });
});

describe("同名文件", () => {
  test("单个：选覆盖", async () => {
    const shell = await pending(conflict("甲"));
    const { app, says } = shell;
    expect(says("重命名并下载")).toBe(true);
    expect(says("大小相同")).toBe(true);
    await app.press("id:conflict-overwrite");
    await app.press(CONFIRM);
    expect(answers(shell)).toEqual([{ requestId: "甲", outcome: { kind: "fileExists", action: "overwrite" } }]);
  });

  test("多个：统一处理后单独改一个", async () => {
    const shell = await pending(conflict("甲"), conflict("乙"));
    const { app, says } = shell;
    await app.press("id:conflict-skip");
    expect(says("保留 2 个已有文件")).toBe(true);
    await app.press("id:conflict-menu-乙");
    await app.press("text:覆盖");
    expect(says("按所选方式处理 2 个文件")).toBe(true);
    await app.press(CONFIRM);
    expect(answers(shell)).toEqual([
      { requestId: "甲", outcome: { kind: "fileExists", action: "skip" } },
      { requestId: "乙", outcome: { kind: "fileExists", action: "overwrite" } },
    ]);
  });

  test("有文件不能跳过时，不提供全部跳过", async () => {
    const { app } = await pending(conflict("甲"), conflict("乙", ["rename", "overwrite"]));
    expect(app.shows("id:conflict-skip")).toBe(false);
  });

  test("取消成功时说明任务保持暂停", async () => {
    const { app, until } = await pending(conflict("甲"));
    await app.press("id:selection-cancel");
    await until("任务保持暂停");
  });

  test("取消时别处已答复，不说任务保持暂停", async () => {
    const { app, fake, says, until } = await pending(conflict("甲"), conflict("乙"));
    fake.fail(RESOLVE, new BridgeError("conflict", "resolved"), 1);
    await app.press("id:selection-cancel");
    fake.core().daemon({ type: "selectionResolved", data: { requestId: "甲" } });
    await until("已在其他设备上完成选择");
    expect(says("任务保持暂停")).toBe(false);
  });

  test("取消时已到时间，说明按默认项继续了", async () => {
    const { app, fake, says, until } = await pending({ ...conflict("甲"), deadlineUnixMs: Date.now() - 1000 });
    fake.fail(RESOLVE, new BridgeError("notFound", "gone"));
    await app.press("id:selection-cancel");
    fake.core().daemon({ type: "selectionResolved", data: { requestId: "甲" } });
    await until("已按默认项开始下载");
    expect(says("任务保持暂停")).toBe(false);
  });

  test("取消答复 cancelled；失败的留下并写明原因", async () => {
    const shell = await pending(conflict("甲"), conflict("乙"));
    const { app, fake, says } = shell;
    fake.fail(RESOLVE, new BridgeError("internal", "boom"), 1);
    await app.press("id:selection-cancel");
    await app.waitUntil(() => says("文件已存在") && app.enabled(CONFIRM));
    expect(answers(shell)).toEqual([
      { requestId: "甲", outcome: { kind: "cancelled" } },
      { requestId: "乙", outcome: { kind: "cancelled" } },
    ]);
  });
});
