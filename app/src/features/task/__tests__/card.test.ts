import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import type { FakeHost } from "../../../bridge/fake/host";
import { sampleTask } from "../../../bridge/fake/samples";
import { METHOD, TASK_STATUS, type TaskDto } from "../../../shared/protocol";
import { folderSheetAt } from "../../../shell/__tests__/harness";
import { change, openTask, type Screen, type TaskOptions } from "./harness";

const CARD = "/storage/1281-D69C/Movies";
const PHONE = "/storage/emulated/0/Movies";
const CHECK = "files.checkDirectory";
const REDOWNLOAD = "session.redownloadTask";

const DENIED = "io error: Permission denied (os error 13)";
const STORAGE = "无法读写保存位置";
const PERMISSION = "无法写入保存目录";
const UNAVAILABLE = "存储卡不可用";

/** 安卓上的措辞，以及卡正常时的说明。 */
const FAILURES: readonly (readonly [message: string, reason: string])[] = [
  ["io error: I/O error (os error 5)", STORAGE],
  ["io error: No such device (os error 19)", STORAGE],
  ["io error: No such file or directory (os error 2)", STORAGE],
  ["io error: Transport endpoint is not connected (os error 107)", STORAGE],
  [DENIED, PERMISSION],
];

/** 与外壳一致：卡没有挂载时检查以失败结束，不返回结果。 */
const PULLED = new BridgeError("unavailable", "storage is not mounted");

interface Setup {
  /** 外壳检查这张卡时的失败；不给就是卡正常。 */
  problem?: BridgeError;
  task?: Partial<TaskDto>;
  options?: TaskOptions;
  before?: (core: FakeCore, fake: FakeHost) => void;
}

const openFailed = ({ problem, task, options, before }: Setup): Promise<Screen> =>
  openTask(
    "t-failed",
    (core, fake) => {
      change(core, "t-failed", { saveDir: CARD, errorMessage: DENIED, ...task });
      if (problem !== undefined) fake.fail(CHECK, problem, Number.POSITIVE_INFINITY);
      before?.(core, fake);
    },
    options,
  );

const banner = ({ app }: Screen): string => app.texts("id:task-failure").join("\n");

describe("失败的任务在存储卡上", () => {
  for (const [errorMessage, reason] of FAILURES) {
    test(`拔出后只说卡：${errorMessage}`, async () => {
      const screen = await openFailed({ problem: PULLED, task: { errorMessage } });
      const { app, until } = screen;
      await until(UNAVAILABLE);
      expect(banner(screen)).not.toMatch(/链接|网络|权限|请求头/);
      expect(app.shows("role:button[更换目录]")).toBe(true);
      expect(app.shows("role:button[重试]")).toBe(true);
    });

    test(`卡正常时照原因说明：${errorMessage}`, async () => {
      const screen = await openFailed({ task: { errorMessage } });
      await screen.until(reason);
      expect(screen.fake.argsOf(CHECK)).toEqual([{ path: CARD }]);
      expect(banner(screen)).not.toMatch(/存储卡不可用|更换链接/);
      expect(screen.app.shows("role:button[更换目录]")).toBe(true);
    });
  }

  test("卡没有响应与拔出一样", async () => {
    const { until } = await openFailed({ problem: new BridgeError("timeout", "no answer") });
    await until(UNAVAILABLE);
  });

  for (const [name, check, text, button] of [
    ["只能读", { needsAccess: false, freeBytes: 8 * 1024 ** 3 }, "存储卡现在不能写入", "更换目录"],
    ["已经写满", { needsAccess: false, freeBytes: 0 }, "存储空间不足", "清理空间"],
    ["还没有允许访问", { needsAccess: true, freeBytes: null }, "请允许访问这个目录", "更换目录"],
  ] as const) {
    test(`卡插着但${name}`, async () => {
      const { app, until } = await openFailed({
        before: (_, fake) => {
          fake.handlers[CHECK] = () => Promise.resolve({ writable: false, removable: true, ...check });
        },
      });
      await until(text);
      expect(app.shows(`role:button[${button}]`)).toBe(true);
    });
  }

  test("检查完之前不先给出可能不对的原因", async () => {
    let answer = (): void => {};
    const screen = await openFailed({
      problem: PULLED,
      before: (_, fake) => {
        answer = fake.hold(CHECK);
      },
    });
    await screen.until("正在检查存储卡");
    expect(banner(screen)).not.toContain(PERMISSION);
    answer();
    await screen.until(UNAVAILABLE);
  });

  test("插回后回到应用，改按原来的错误说明", async () => {
    const { fake, says, until } = await openFailed({ problem: PULLED });
    await until(UNAVAILABLE);
    fake.heal(CHECK);
    fake.emit("lifecycle", { visible: false });
    fake.emit("lifecycle", { visible: true });
    await until(PERMISSION);
    expect(says(UNAVAILABLE)).toBe(false);
  });

  for (const [name, task, options] of [
    ["内部存储", { saveDir: PHONE }, undefined],
    ["其他主机", {}, { currentId: "nas" }],
  ] as const) {
    test(`${name}上的任务不检查这台手机的卡`, async () => {
      const { fake, until } = await openFailed({ problem: PULLED, task, options });
      await until(PERMISSION);
      expect(fake.argsOf(CHECK)).toEqual([]);
    });
  }
});

describe("从拔出的卡换到别的目录", () => {
  /** 主机搬不走取不到的文件，见 `native/daemon/src/actor/task_edit.rs`。 */
  const refuseToMove = (core: FakeCore) =>
    core.respond(METHOD.DAEMON_TASK_EDIT, () => {
      throw new BridgeError(
        "conflict",
        "The source file is missing. Restore it to its original location or download it again before moving it.",
      );
    });

  const BANNER = "role:button[更换目录]";
  const ENTRIES = [
    ["失败横幅", BANNER],
    ["概览", "id:task-dir"],
  ] as const;

  /** 选好手机里的目录；这个目录能写。 */
  async function changeFolder(entry: string, task: Partial<TaskDto>, before?: (core: FakeCore) => void): Promise<Screen> {
    const screen = await openFailed({
      problem: PULLED,
      task,
      before: (core, fake) => {
        folderSheetAt(PHONE)(fake);
        before?.(core);
      },
    });
    await screen.until(UNAVAILABLE);
    screen.fake.heal(CHECK);
    screen.app.onDialog(() => "重新下载");
    await screen.app.press(entry);
    await screen.app.press("id:folder-choose");
    return screen;
  }

  for (const [place, entry] of ENTRIES) {
    test(`从${place}换，下到一半的文件搬不过来：在新目录从头下载，页面换到新任务`, async () => {
      const { app, fake, says } = await changeFolder(entry, {}, (core) => {
        refuseToMove(core);
        core.respond(REDOWNLOAD, () => {
          core.daemon(
            { type: "tasksDeleted", data: { taskIds: ["t-failed"] } },
            { type: "taskChanged", data: sampleTask({ taskId: "t-again", saveDir: PHONE, status: TASK_STATUS.preparing }) },
          );
          return { taskId: "t-again" };
        });
      });
      await app.waitFor("id:task-failure", { state: "gone" });
      // 会丢掉已下载的部分，先问过。
      expect(app.dialogs().map(({ title }) => title)).toEqual(["重新下载「update-3.2.bin」？"]);
      const calls = fake.argsOf<{ taskId: string; request: Partial<TaskDto> }>(REDOWNLOAD);
      expect(calls.map(({ taskId, request }) => [taskId, request.saveDir])).toEqual([["t-failed", PHONE]]);
      await app.waitFor("id:task-state");
      expect(says("已从列表移除")).toBe(false);
    });

    test(`从${place}换，还没有下载内容：直接改目录，接着重试原来的任务`, async () => {
      const { app, core, fake } = await changeFolder(entry, { downloadedBytes: 0 });
      await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_RESUME).length === 1);
      expect(core.task("t-failed").saveDir).toBe(PHONE);
      expect(fake.argsOf(REDOWNLOAD)).toEqual([]);
    });
  }

  test("不能重新下载的任务写明搬不过去", async () => {
    const { fake, until } = await changeFolder(BANNER, { requestMethod: "POST" }, refuseToMove);
    await until("文件已不在原来的位置，不能移动");
    expect(fake.argsOf(REDOWNLOAD)).toEqual([]);
  });
});
