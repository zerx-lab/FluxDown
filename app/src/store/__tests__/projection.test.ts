import { describe, expect, test } from "nsh/test";
import type { WireItem } from "../../bridge";
import { sampleTask } from "../../bridge/fake/samples";
import { awaitsRetry } from "../../features/task/model";
import type { DaemonEvent, TaskDto } from "../../shared/protocol";
import { TASK_STATUS } from "../../shared/protocol";
import { countUpdates, settle, storeOn } from "./harness";

const numbered = (count: number): TaskDto[] =>
  Array.from({ length: count }, (_, index) => sampleTask({ taskId: `n-${index}`, fileName: `${index}.zip` }));

describe("归约与合批", () => {
  test("一批进度只更新一次，只惊动变过的任务", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const { data } = session.current();
    const moving = countUpdates(() => data.task("t-iso"));
    const speed = countUpdates(() => data.taskView("t-iso"));
    const paused = countUpdates(() => data.taskView("t-paused"));
    const queues = countUpdates(() => data.daemonField("queues"));
    const names = countUpdates(() => data.transfers.ids());
    const whole = countUpdates(() => data.snapshot());

    const before = data.task("t-iso")?.downloadedBytes ?? 0;
    fake.core().advance(1000);
    expect((data.task("t-iso")?.downloadedBytes ?? 0) > before).toBe(true);
    expect([moving(), speed(), paused(), queues(), names(), whole()]).toEqual([1, 1, 0, 0, 0, 1]);
  });

  test("分段单独到达时刷新那个任务", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const { data } = session.current();
    const updates = countUpdates(() => data.taskRuntime("t-paused"));
    fake.core().daemon({
      type: "engine",
      data: {
        type: "segmentProgress",
        taskId: "t-paused",
        totalBytes: 100,
        segmentCount: 1,
        segments: [{ index: 0, startByte: 0, endByte: 99, downloadedBytes: 40 }],
      },
    });
    expect(updates()).toBe(1);
    expect(data.taskRuntime("t-paused")?.segments.map(({ downloadedBytes }) => downloadedBytes)).toEqual([40]);
  });

  test("传输名单与合计随任务状态变化", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const { transfers } = session.current().data;
    expect(transfers.ids()).toEqual(["t-iso", "t-stream", "t-preparing"]);

    fake.core().advance(1000);
    expect(transfers.totals().downloadBps).toBe(8.2 * 1024 * 1024 + 1.6 * 1024 * 1024);

    await session.rpc.daemon.task.pause({ taskId: "t-iso" });
    expect(transfers.ids()).toEqual(["t-stream", "t-preparing"]);
    expect(transfers.totals().count).toBe(2);
    await session.rpc.daemon.task.resume({ taskId: "t-iso" });
    expect(transfers.ids()).toEqual(["t-stream", "t-preparing", "t-iso"]);
  });

  test("进度里的失败是在等自动重试，主机补发任务行才算失败；带 deleted 的是删除", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const { data } = session.current();
    const core = fake.core();
    const report = (status: number, errorMessage: string) => core.daemon(core.progress("t-iso", { status, errorMessage }));

    report(TASK_STATUS.error, "connection reset");
    expect(data.transfers.ids().includes("t-iso")).toBe(true);
    expect(awaitsRetry(data.taskView("t-iso")!)).toBe(true);
    report(TASK_STATUS.preparing, "");
    expect(awaitsRetry(data.taskView("t-iso")!)).toBe(false);

    report(TASK_STATUS.error, "connection reset");
    core.daemon({ type: "taskChanged", data: { ...data.task("t-iso")!, status: TASK_STATUS.error } });
    expect(data.taskView("t-iso")?.state).toBe("failed");
    expect(data.transfers.ids().includes("t-iso")).toBe(false);

    report(TASK_STATUS.error, "deleted");
    expect(data.task("t-iso")).toBe(undefined);
  });

  /** `t-iso` 以同一个原因失败的几种推送，以及界面怎么显示它。 */
  async function failing() {
    const { fake, session } = storeOn();
    await session.start();
    const { data } = session.current();
    const core = fake.core();
    const failed = { status: TASK_STATUS.error, errorMessage: "disk full" };
    return {
      core,
      data,
      frame: () => core.progress("t-iso", failed),
      row: (): DaemonEvent => ({ type: "taskChanged", data: { ...core.task("t-iso"), ...failed } }),
      table: (errorMessage = failed.errorMessage): DaemonEvent => ({
        type: "engine",
        data: {
          type: "tasksSnapshot",
          tasks: core.snapshot.daemon.tasks.map((task) => (task.taskId === "t-iso" ? { ...task, ...failed, errorMessage } : task)),
        },
      }),
      retrying: (retryPendingTasks: number): DaemonEvent => ({
        type: "runtimeStatsChanged",
        data: { ...core.snapshot.daemon.runtimeStats, retryPendingTasks },
      }),
      shown: () => {
        const view = data.taskView("t-iso")!;
        return awaitsRetry(view) ? "waiting" : view.state;
      },
    };
  }

  test("最终失败的任务行先到、进度后到，仍是失败；重新开始之后再出错才是等重试", async () => {
    const { core, frame, row, shown } = await failing();
    core.daemon(row());
    core.daemon(frame());
    expect(shown()).toBe("failed");
    core.daemon(core.progress("t-iso", { status: TASK_STATUS.preparing }), frame());
    expect(shown()).toBe("waiting");
    core.daemon(row(), frame());
    expect(shown()).toBe("failed");
  });

  test("等重试时来了整表仍在等，别的失败不变；没有任务在等时按失败显示", async () => {
    const { core, data, frame, retrying, shown, table } = await failing();
    core.daemon(frame(), retrying(1));
    core.daemon(table());
    expect([shown(), data.taskView("t-failed")?.state]).toEqual(["waiting", "failed"]);
    core.daemon(retrying(0), table());
    expect(shown()).toBe("failed");
  });

  test("等重试时换了链接，主机清空原因并撤掉重试：不再算在等", async () => {
    const { core, frame, retrying, shown, table } = await failing();
    core.daemon(frame(), retrying(2));
    expect(shown()).toBe("waiting");
    core.daemon(table(""));
    expect(shown()).toBe("failed");
  });

  test("任务组成员只在增减时更新", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const { data } = session.current();
    const members = data.groupTaskIds("g-trip");
    const updates = countUpdates(() => data.groupTaskIds("g-trip"));
    expect(members.length > 1).toBe(true);

    const [first = ""] = members;
    await session.rpc.daemon.task.rename({ taskId: first, fileName: "renamed.jpg" });
    expect(updates()).toBe(0);
    fake.core().daemon({ type: "taskDeleted", data: { taskId: first } });
    expect(updates()).toBe(1);
    expect(data.groupTaskIds("g-trip")).toEqual(members.slice(1));
  });
});

describe("会话阶段", () => {
  test("整表重新载入期间沿用旧表，可以操作", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const core = fake.core();
    const full = core.snapshot;
    core.daemon({ type: "tablesReloading", data: { tasks: full.daemon.tasks.length } });
    expect(session.phase()).toBe("syncing");
    expect(session.readonly()).toBe(false);
    expect(session.current().data.task("t-iso")?.taskId).toBe("t-iso");
    core.replace(full);
    expect(session.phase()).toBe("ready");
  });

  test("任务超过一页的主机收满各页才算完整", async () => {
    const { fake, session } = storeOn();
    const core = fake.core();
    core.replace({ ...core.snapshot, daemon: { ...core.snapshot.daemon, tasks: numbered(1300) } });
    await session.start();
    expect(session.phase()).toBe("ready");
    expect(session.current().data.current?.daemon.tasks.length).toBe(1300);
    expect(session.current().data.task("n-1299")?.fileName).toBe("1299.zip");
    core.daemon({ type: "taskDeleted", data: { taskId: "n-7" } });
    expect(session.current().data.task("n-7")).toBe(undefined);
  });

  test("收页期间沿用旧表；中途来了新快照，已收的页作废", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const core = fake.core();
    const { data } = session.current();
    const header = (taskTotal: number, queueTotal: number): WireItem => ({
      t: "snapshot",
      hello: core.hello,
      snapshot: { ...core.snapshot, daemon: { ...core.snapshot.daemon, tasks: [], queuePositions: [], taskTotal, queueTotal } },
    });
    const [first, second, third] = numbered(3) as [TaskDto, TaskDto, TaskDto];
    const position = { taskId: "n-2", position: 1, order: 10 };

    core.send([header(2, 1)]);
    core.send([{ t: "page", tasks: [first], queuePositions: [] }]);
    expect([session.phase(), data.task("t-iso")?.taskId, data.task("n-0")]).toEqual(["syncing", "t-iso", undefined]);

    core.send([header(2, 1)]);
    core.send([{ t: "page", tasks: [second, third], queuePositions: [] }]);
    expect(session.phase()).toBe("syncing");
    core.send([{ t: "page", tasks: [], queuePositions: [position] }]);
    expect(session.phase()).toBe("ready");
    expect(data.current?.daemon.tasks.map(({ taskId }) => taskId)).toEqual(["n-1", "n-2"]);
    expect(data.daemonField("queuePositions")).toEqual([position]);
    expect(data.task("t-iso")).toBe(undefined);
  });

  test("断线时留着最后的数据并变为只读", async () => {
    const { fake, session } = storeOn();
    await session.start();
    fake.core().disconnect();
    expect(session.phase()).toBe("stale");
    expect(session.readonly()).toBe(true);
    expect(session.current().data.task("t-iso")?.taskId).toBe("t-iso");
    fake.core().reconnect();
    expect(session.phase()).toBe("ready");
  });

  test("会话结束后可以重新打开，期间数据还在", async () => {
    const { fake, session } = storeOn();
    await session.start();
    fake.core().crash({ code: "authRequired", message: "access key rejected" });
    expect(session.phase()).toBe("failed");
    expect(session.error()?.code).toBe("authRequired");
    expect(session.current().data.task("t-iso")?.taskId).toBe("t-iso");

    await session.retry();
    expect(session.phase()).toBe("ready");
    expect(session.error()).toBe(null);
    await settle();
    expect(fake.sessions("local")).toBe(1);
  });

  test("首批先于打开的返回值到达也不丢", async () => {
    const { session } = storeOn({ earlyWire: true });
    expect(await session.start()).toBe(true);
    expect(session.phase()).toBe("ready");
  });
});
