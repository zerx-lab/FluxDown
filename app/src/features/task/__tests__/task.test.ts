import { describe, expect, test } from "nsh/test";
import type { FakeCore } from "../../../bridge/fake/core";
import { createFakeHost } from "../../../bridge/fake/host";
import { BridgeError } from "../../../bridge";
import { sampleRuntime, sampleTask } from "../../../bridge/fake/samples";
import { METHOD, TASK_STATUS, type TaskActivityDto, type TaskActivityPage, type TaskActivityQuery } from "../../../shared/protocol";
import { openFixture } from "../../../shell/__tests__/harness";
import { change, openTask } from "./harness";

describe("顶部", () => {
  test("进度随推送更新", async () => {
    const { app, core, until } = await openTask("t-iso");
    await until("ubuntu-26.04-desktop-arm64.iso");
    await until("2.1\u00a0GB / 4.6\u00a0GB");
    core.advance(60_000);
    await app.waitUntil(() => !app.texts().some((text) => text.includes("2.1\u00a0GB / 4.6\u00a0GB")));
  });

  test("断线后写明正在重连，进度留在断开前，不再写剩余时间", async () => {
    const { app, core, says, until } = await openTask("t-iso", (host) => change(host, "t-iso", { downloadedBytes: 512, totalBytes: 1024 }));
    core.daemon(core.progress("t-iso", { status: TASK_STATUS.downloading, downloadedBytes: 512, totalBytes: 1024, speed: 1 }));
    await until("50%");
    await until("剩余");
    core.disconnect();
    await until("与「本机」的连接断开了，正在重连");
    expect(says("剩余")).toBe(false);
    expect(app.count("text:重新连接后可用")).toBe(0);
    expect(app.shows("text:50%")).toBe(true);
  });

  test("大小未知时写已下载的大小，不写百分比", async () => {
    const { until, app } = await openTask("t-stream");
    await until("大小未知");
    expect(app.texts().some((text) => text.includes("%"))).toBe(false);
  });

  test("录制没存好时不给改属性的入口，存好后恢复", async () => {
    const { app, core } = await openTask("t-iso", (fake) => change(fake, "t-iso", { recordFlv: true }));
    await app.waitFor("id:task-queue");
    for (const id of ["task-limit", "task-schedule", "task-category", "task-tags", "task-link-edit"]) expect(app.shows(`id:${id}`)).toBe(false);
    change(core, "t-iso", { status: TASK_STATUS.completed });
    await app.waitFor("id:task-tags");
    await app.waitFor("id:task-category");
  });

  test("0 字节、没有扩展名的已完成任务", async () => {
    const { until } = await openTask("t-noext");
    await until("LICENSE");
    await until("0\u00a0B");
  });

  test("已完成的任务写出平均、峰值与用时；旧主机没有记录就不写", async () => {
    const record = { taskId: "t-photo", bucketSecs: 1, samples: [1, 3, 2], activeSecs: 3, transferredBytes: 6 * 1024 * 1024, peakBps: 3 * 1024 * 1024 };
    for (const answer of [record, null]) {
      const { app, says, until } = await openTask("t-photo", (core) => core.respond(METHOD.DAEMON_TASK_SPEED_HISTORY, () => answer));
      if (answer !== null) await until("平均速度");
      await app.wait(200);
      expect([says("平均速度"), says("2.0\u00a0MB/s"), says("3.0\u00a0MB/s")]).toEqual(Array(3).fill(answer !== null));
    }
  });

  const SAMPLES = Array.from({ length: 60 }, (_, index) => (index + 1) * 1024 * 1024);
  const LONG_RECORD = { bucketSecs: 1, samples: SAMPLES, activeSecs: 60, transferredBytes: 60 * 1024 * 1024, peakBps: 60 * 1024 * 1024 };

  test("拖动曲线读出那一刻的速度，松手恢复", async () => {
    const { app, until } = await openTask("t-paused", (core) =>
      core.respond(METHOD.DAEMON_TASK_SPEED_HISTORY, () => ({ ...LONG_RECORD, taskId: "t-paused" })),
    );
    const caption = () => app.texts("id:task-curve-caption").join("");
    await app.waitFor("id:task-curve-caption");
    // 峰值在「速度」一节里写过了，图下不再写。
    expect(caption()).toBe("速度曲线");
    await app.drag("id:task-curve", { x: 40 });
    await app.waitUntil(() => caption() === "速度曲线");
    await app.dragAndHold("id:task-curve", { x: 40 });
    await until("开始后");
    expect(app.texts("id:task-curve-caption").join("")).toMatch(/^开始后 \d+\u00a0秒 · \d+\.0\u00a0MB\/s$/);
  });

  test("失败时先说原因：头部不画曲线，移到「速度」一节", async () => {
    const { app } = await openTask("t-failed", (core) =>
      core.respond(METHOD.DAEMON_TASK_SPEED_HISTORY, () => ({ ...LONG_RECORD, taskId: "t-failed" })),
    );
    await app.waitFor("id:task-speed-record");
    await app.waitFor("id:task-curve");
    const curve = app.layout("id:task-curve")?.y ?? 0;
    expect(curve).toBeGreaterThan(app.layout("id:task-failure")?.y ?? Number.POSITIVE_INFINITY);
  });

  test("不在概况时仍看得到进度，点按回到概况；已完成的没有", async () => {
    const { app, says } = await openTask("t-iso");
    expect(app.shows("id:task-mini")).toBe(false);
    await app.press("id:task-tab-log");
    await app.waitFor("id:task-mini");
    expect(says("45% · ")).toBe(true);
    await app.press("id:task-mini");
    await app.waitFor("id:task-mini", { state: "gone" });
    await app.waitFor("id:task-state");

    const done = await openTask("t-photo");
    await done.app.press("id:task-tab-log");
    expect(done.app.shows("id:task-mini")).toBe(false);
  });

  test("头部滚走后标题栏写出文件名，换分段从头开始", async () => {
    const { app, says } = await openTask("t-paused", undefined, { width: 390, height: 480 });
    expect(says("任务详情")).toBe(true);
    await app.scroll("id:task-dir", 400);
    await app.waitUntil(() => !says("任务详情"));
    await app.press("id:task-tab-log");
    await app.press("id:task-tab-overview");
    await app.waitUntil(() => says("任务详情"));
  });

  test("任务被删除时离开并说明", async () => {
    const { app, core, until } = await openTask("t-paused");
    core.daemon({ type: "tasksDeleted", data: { taskIds: ["t-paused"] } });
    await until("已从列表移除");
    expect(app.shows("id:task-state")).toBe(false);
  });

  test("换主机后离开，即使那台主机上有编号相同的任务", async () => {
    const { app, says } = await openTask("t-iso", undefined, { width: 1024, height: 768 });
    await app.press("role:button[换主机]");
    await app.waitUntil(() => !app.shows("id:task-state"));
    expect(says("已从列表移除")).toBe(false);
  });
});

describe("重新下载", () => {
  const CALL = "session.redownloadTask";

  /** 在菜单里确认之后，请求还没有答复，主机已经先删掉原来的任务。 */
  async function redownload() {
    const screen = await openTask("t-photo");
    const { app, core, fake, says } = screen;
    const answer = fake.hold(CALL);
    app.onDialog(() => "重新下载");
    await app.press("id:task-more");
    await app.press("重新下载");
    await app.waitUntil(() => fake.argsOf(CALL).length === 1);
    core.daemon({ type: "tasksDeleted", data: { taskIds: ["t-photo"] } });
    await app.waitFor("id:task-state", { state: "gone" });
    expect(says("已从列表移除")).toBe(false);
    return { ...screen, answer };
  }

  test("换到接手的任务，答复先于新任务到达也不离开", async () => {
    const { app, core, says, answer } = await redownload();
    core.respond(CALL, () => ({ taskId: "t-again" }));
    answer();
    await app.wait(500);
    expect(says("任务详情")).toBe(true);
    core.daemon({ type: "taskChanged", data: sampleTask({ taskId: "t-again", fileName: "again.jpg", status: TASK_STATUS.preparing }) });
    await app.waitFor("id:task-state");
    expect(says("again.jpg")).toBe(true);
    expect(says("已从列表移除")).toBe(false);
  });

  test("没有成功、原任务又已经删掉时离开，不一直等", async () => {
    const { app, fake, says, answer } = await redownload();
    fake.fail(CALL, new BridgeError("unavailable", "lost"));
    answer();
    await app.waitUntil(() => !says("任务详情"));
  });

  test("失败横幅的「重新下载」请求期间不能再按一次", async () => {
    const { app, fake } = await openTask("t-failed", (core) =>
      change(core, "t-failed", { errorMessage: "checksum mismatch: expected 1f, got 2e", downloadedBytes: 0 }),
    );
    const answer = fake.hold(CALL);
    await app.press("role:button[重新下载]");
    await app.waitUntil(() => !app.enabled("role:button[重新下载]"));
    expect(fake.argsOf(CALL)).toHaveLength(1);
    answer();
  });
});

test("清理空间：没勾选时删除按不下去，勾选后点关闭不弹确认，点删除按钮才弹", async () => {
  const { app, says, until } = await openTask("t-failed", (core) =>
    change(core, "t-failed", { errorMessage: "io error: No space left on device (os error 28)" }),
  );
  const pick = async () => {
    await app.press("role:button[清理空间]");
    await app.waitFor("id:free-space-sheet");
    expect(app.accessibility("role:button[选择要删除的下载]")?.disabled).toBe(true);
    await app.press("text:aurora-over-tromso.jpg");
    await until("删除 1 个");
    return app.texts().find((text) => text.startsWith("删除 1 个"))!;
  };
  await pick();
  await app.press("id:free-space-sheet >> role:button[关闭]");
  await app.waitFor("id:free-space-sheet", { state: "gone" });
  await app.wait(600);
  expect(says("确认删除这些任务")).toBe(false);
  await app.press(await pick());
  await until("确认删除这些任务");
});

describe("核对哈希", () => {
  const HEX = "ab".repeat(32);
  const OTHER = "cd".repeat(32);

  /** 打开已完成的任务，并展开核对的表单。 */
  async function openHash(before?: Parameters<typeof openTask>[1]) {
    const screen = await openTask("t-photo", before);
    await screen.app.press("id:task-hash");
    await screen.app.waitFor("id:task-hash-input");
    return screen;
  }

  for (const [actual, verdict] of [
    [HEX, "通过，文件与期望哈希一致"],
    [OTHER, "不通过，文件与期望哈希不一致"],
  ] as const) {
    test(`带前缀的期望值直接可用：${verdict}`, async () => {
      const { app, fake, until } = await openHash((core) =>
        core.respond(METHOD.DAEMON_TASK_HASH, () => ({ taskId: "t-photo", fileHash: `sha256=${actual}`, matches: actual === HEX })),
      );
      await until("未核对");
      await app.type("id:task-hash-input", `SHA256: ${HEX}`);
      await app.press("id:task-hash-run");
      await until(verdict);
      expect(fake.argsOf(METHOD.DAEMON_TASK_HASH)).toEqual([{ taskId: "t-photo", algorithm: "sha256", expectedHex: HEX }]);
    });
  }

  test("长度不对时不发请求", async () => {
    const { app, until } = await openHash();
    await app.type("id:task-hash-input", "sha1: 1234");
    await until("请输入 40 个十六进制字符");
    expect(app.enabled("id:task-hash-run")).toBe(false);
  });

  test("任务自带的期望值对不上：打开就写明，只计算也不改口", async () => {
    const { app, fake, says, until } = await openTask("t-photo", (core) => {
      change(core, "t-photo", { checksum: `sha256=${HEX}`, fileHash: `sha256=${OTHER}` });
      core.respond(METHOD.DAEMON_TASK_HASH, () => ({ taskId: "t-photo", fileHash: `sha256=${OTHER}`, matches: null }));
    });
    await until("不通过，文件与期望哈希不一致");
    await app.press("id:task-hash");
    await app.press("id:task-hash-run");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_HASH).length === 1);
    await app.waitUntil(() => app.enabled("id:task-hash-run"));
    expect(says("不通过，文件与期望哈希不一致")).toBe(true);
  });

  test("粘贴校验文件里的一行：去掉首尾空白，认出算法后不能改选别的", async () => {
    const { app, fake, until } = await openHash();
    expect(app.enabled("role:radio[MD5]")).toBe(true);
    await fake.handlers["clipboard.write"]!({ text: `${HEX}  photo.zip\n` });
    await app.press("role:button[粘贴]");
    await until("已认出是 SHA-256");
    expect(app.value("id:task-hash-input")).toBe(`${HEX}  photo.zip`);
    expect(app.enabled("role:radio[MD5]")).toBe(false);
  });
});

test("大小未知的下载，分段写下载中，不写已完成", async () => {
  const { app, core, says, until } = await openTask("t-stream");
  const segment = { index: 0, startByte: 0, endByte: 0, downloadedBytes: 5_000_000, active: true };
  // 序号不比现有的新，会被当成过期的采样丢掉。
  const runtime = sampleRuntime("t-stream", segment.downloadedBytes, 0, core.now, 1000);
  core.daemon({ type: "taskRuntimeChanged", data: { ...runtime, segments: [segment] } });
  await app.press("id:task-tab-connections");
  await app.press("role:button[分段进度]");
  await until("第 1 段 · 下载中");
  expect(says("已完成")).toBe(false);
});

describe("重命名", () => {
  async function openRename() {
    const fake = createFakeHost();
    const screen = await openFixture(fake, "./fixtures/task.tsx", { clock: {} });
    await screen.app.press("role:button[重命名文件]");
    await screen.app.waitUntil(() => screen.app.shows("id:rename-stem"));
    return screen;
  }

  test("只改主名，扩展名保留", async () => {
    const { app, fake } = await openRename();
    expect(app.value("id:rename-extension")).toBe("tar.zst");
    await app.clear("id:rename-stem");
    await app.type("id:rename-stem", "a");
    await app.press("id:rename-save");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_RENAME).length === 1);
    expect(fake.argsOf(METHOD.DAEMON_TASK_RENAME)).toEqual([{ taskId: "t-paused", fileName: "a.tar.zst" }]);
  });

  test("改过之后可以换回服务器给出的名称", async () => {
    const { app, until } = await openRename();
    await app.clear("id:rename-stem");
    await app.type("id:rename-stem", "a");
    await app.press("id:rename-restore");
    await until("这是服务器给出的名称");
    expect(app.value("id:rename-stem")).toBe("dataset-2026-q3");
  });

  test("沿用已有文件的任务改不了名，写明原因", async () => {
    const { app, fake, until } = await openRename();
    fake.fail(METHOD.DAEMON_TASK_RENAME, new BridgeError("invalidArgument", "shared-source-file"));
    await app.type("id:rename-stem", "-2");
    await app.press("id:rename-save");
    await until("不能从这里重命名");
  });

  test("断线后按回车不发出，输入不丢", async () => {
    const { app, fake, until } = await openRename();
    await app.type("id:rename-stem", "-2");
    fake.core().disconnect();
    await app.waitUntil(() => !app.enabled("id:rename-save"));
    await app.submit("id:rename-stem");
    await until("没有连上");
    expect(fake.argsOf(METHOD.DAEMON_TASK_RENAME)).toEqual([]);
    expect(app.value("id:rename-stem")).toBe("dataset-2026-q3-2");
  });
});

describe("日志", () => {
  const TOTAL = 3000;
  const PAGE = 200;
  const entry = (id: number, patch: Partial<TaskActivityDto> = {}): TaskActivityDto => ({
    id,
    taskId: "t-iso",
    timestampMs: 1_790_000_000_000 + id * 1000,
    kind: "note",
    message: `记录 ${id}`,
    status: null,
    ...patch,
  });

  function journal(core: FakeCore, entries: TaskActivityDto[]): void {
    core.respond(METHOD.DAEMON_TASK_ACTIVITY, (params): TaskActivityPage => {
      const { beforeId, afterId } = params as TaskActivityQuery;
      const range = entries.filter(({ id }) => (beforeId == null || id < beforeId) && (afterId == null || id > afterId));
      const page = afterId == null ? range.slice(-PAGE) : range.slice(0, PAGE);
      return {
        entries: page,
        hasMore: range.length > page.length,
        oldestId: entries[0]?.id ?? null,
        newestId: entries.at(-1)?.id ?? null,
        truncated: false,
      };
    });
  }

  test("固定格式的记录换成易读的说法", async () => {
    const { app, until } = await openTask("t-iso", (core) =>
      journal(core, [
        entry(1, { kind: "status", status: TASK_STATUS.downloading, message: "" }),
        entry(2, { kind: "split", message: "segment 0 split child=8 range=0..=1048575" }),
        entry(3, { kind: "error", message: "HTTP 403 Forbidden" }),
      ]),
    );
    await app.press("id:task-tab-log");
    await until("第 1 段拆出第 9 段");
    await until("失败：HTTP 403 Forbidden");
  });

  test("商店版的日志不显示主机的原文", async () => {
    const { app, says, until } = await openTask(
      "t-iso",
      (core) => journal(core, [entry(1, { kind: "error", message: "BT add torrent failed: bad info dictionary" })]),
      { params: { flavor: "store" } },
    );
    await app.press("id:task-tab-log");
    await until("失败：");
    expect(says("torrent")).toBe(false);
  });

  test("很长的日志从末尾打开，往上翻时停在原处，可以回到最新", async () => {
    const entries = Array.from({ length: TOTAL }, (_, index) => entry(index + 1));
    const { app, core, until, says } = await openTask("t-iso", (core) => journal(core, entries));
    const append = (added: TaskActivityDto) => {
      entries.push(added);
      core.daemon({ type: "taskActivityAdded", data: added });
    };
    await app.press("id:task-tab-log");
    await app.press("id:task-log-all");
    await app.waitUntil(() => app.shows("id:log-list"));
    await until(`记录 ${TOTAL}`);
    expect(app.texts().filter((text) => text.startsWith("记录 ")).length).toBeLessThan(120);
    expect(app.shows("id:log-to-end")).toBe(false);

    append(entry(TOTAL + 1));
    await until(`记录 ${TOTAL + 1}`);

    await app.scroll("id:log-list", -1500);
    await app.waitUntil(() => app.shows("id:log-to-end"));
    append(entry(TOTAL + 2));
    await app.wait(500);
    expect(says(`记录 ${TOTAL + 2}`)).toBe(false);

    await app.press("id:log-to-end");
    await until(`记录 ${TOTAL + 2}`);
    await app.waitUntil(() => !app.shows("id:log-to-end"));
  });

  test("打开时查一次，之后靠推送；断线恢复后补上缺的", async () => {
    const entries = [entry(1)];
    const { app, core, fake, until } = await openTask("t-iso", (core) => journal(core, entries));
    const queries = () => fake.argsOf(METHOD.DAEMON_TASK_ACTIVITY).length;
    await app.press("id:task-tab-log");
    await until("记录 1");
    const opened = queries();
    entries.push(entry(2));
    core.daemon({ type: "taskActivityAdded", data: entry(2) });
    await until("记录 2");
    await app.wait(10_000);
    expect(queries()).toBe(opened);

    core.disconnect();
    entries.push(entry(3));
    core.reconnect();
    await until("记录 3");
    expect(queries()).toBe(opened + 1);
  });

  test("取不到时说明并可以重试", async () => {
    let broken = true;
    const { app, until } = await openTask("t-photo", (core) =>
      core.respond(METHOD.DAEMON_TASK_ACTIVITY, () => {
        if (broken) throw new Error("db locked");
        return { entries: [entry(1, { taskId: "t-photo" })], hasMore: false, oldestId: 1, newestId: 1, truncated: false };
      }),
    );
    await app.press("id:task-tab-log");
    await until("无法加载活动记录");
    broken = false;
    await app.press("role:button[重试]");
    await until("记录 1");
  });

  /** 打开完整日志，手里只有最近一页。 */
  async function openFullLog() {
    const entries = Array.from({ length: PAGE * 2 + 50 }, (_, index) => entry(index + 1));
    const screen = await openTask("t-iso", (core) => journal(core, entries));
    await screen.app.press("id:task-tab-log");
    await screen.app.press("id:task-log-all");
    await screen.until(`记录 ${entries.length}`);
    return { ...screen, entries };
  }

  test("复制日志取齐更早的页；取不到时说明，什么也不复制", async () => {
    const { app, fake, until, entries } = await openFullLog();
    fake.fail(METHOD.DAEMON_TASK_ACTIVITY, new BridgeError("timeout", "timeout"));
    await app.press("id:log-copy");
    await until("没有取到全部日志");
    expect(fake.argsOf("clipboard.write")).toHaveLength(0);
    await app.press("id:log-copy");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    const [{ text }] = fake.argsOf<{ text: string }>("clipboard.write");
    const lines = text.split("\n");
    expect(lines).toHaveLength(entries.length);
    expect(lines[0]).toMatch(/记录 1$/);
  });

  test("详情里的日志卡片直接复制全部日志，不只是显示的几条", async () => {
    const entries = Array.from({ length: PAGE + 20 }, (_, index) => entry(index + 1));
    const { app, fake } = await openTask("t-iso", (core) => journal(core, entries));
    await app.press("id:task-tab-log");
    await app.press("id:task-log-copy");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    const [{ text }] = fake.argsOf<{ text: string }>("clipboard.write");
    expect(text.split("\n")).toHaveLength(entries.length);
  });

  test("更早的记录取不到时停下转圈，点重试接着取", async () => {
    const { app, fake, says, until } = await openFullLog();
    const queries = () => fake.argsOf(METHOD.DAEMON_TASK_ACTIVITY).length;
    fake.fail(METHOD.DAEMON_TASK_ACTIVITY, new BridgeError("timeout", "timeout"), Number.POSITIVE_INFINITY);
    await app.scroll("id:log-list", -100_000);
    await until("无法加载活动记录");
    expect(says("正在加载")).toBe(false);
    const failed = queries();
    fake.heal(METHOD.DAEMON_TASK_ACTIVITY);
    await app.press("role:button[重试]");
    await app.waitUntil(() => queries() > failed && !says("无法加载活动记录"));
  });
});
