// 按队列计数与取任务：结果与扫一遍全表相同，无关的变化不更新。
import { describe, expect, test } from "nsh/test";
import { sampleTask } from "../../bridge/fake/samples";
import type { DaemonEvent, TaskDto } from "../../shared/protocol";
import { MAIN_QUEUE_ID, TASK_STATUS } from "../../shared/protocol";
import type { TestStore } from "./harness";
import { countUpdates, storeOn } from "./harness";
import { dice, randomTask } from "./randomTasks";

const QUEUES = [MAIN_QUEUE_ID, "q1"];

async function open(tasks: TaskDto[]): Promise<TestStore> {
  const store = storeOn();
  const core = store.fake.core();
  const { snapshot } = core;
  core.replace({ ...snapshot, daemon: { ...snapshot.daemon, tasks } });
  await store.session.start();
  return store;
}

const paused = (taskId: string, change: Partial<TaskDto> = {}): TaskDto =>
  sampleTask({ taskId, status: TASK_STATUS.paused, ...change });

const names = (tasks: readonly TaskDto[]): string[] => tasks.map(({ taskId }) => taskId).sort();

describe("按队列计数与取任务", () => {
  test("其他任务的进度不更新；换队列只更新两边", async () => {
    const running = sampleTask({ taskId: "run", status: TASK_STATUS.downloading, totalBytes: 100 });
    const store = await open([running, paused("a"), paused("b", { queueId: "q1" }), paused("c", { queueId: "q2" })]);
    const core = store.fake.core();
    const { queues } = store.session.current().data;
    const updates = [MAIN_QUEUE_ID, "q1", "q2"].flatMap((queueId) => [
      countUpdates(() => queues.count(queueId)),
      countUpdates(() => queues.startable(queueId)),
    ]);
    const counted = (): number[] => updates.map((read) => read());

    core.daemon({ type: "taskChanged", data: { ...running, downloadedBytes: 50 } });
    expect(counted()).toEqual([0, 0, 0, 0, 0, 0]);
    core.daemon({ type: "taskChanged", data: paused("a", { queueId: "q1" }) });
    expect(counted()).toEqual([1, 1, 1, 1, 0, 0]);
    expect([queues.count(MAIN_QUEUE_ID), queues.count("q1")]).toEqual([
      { total: 1, unfinished: 1 },
      { total: 2, unfinished: 2 },
    ]);
    // 改名不改数目，但名单里的任务要换成新的。
    core.daemon({ type: "taskChanged", data: paused("c", { queueId: "q2", fileName: "renamed.zip" }) });
    expect(counted()).toEqual([1, 1, 1, 1, 0, 1]);
    expect(queues.startable("q2").map(({ fileName }) => fileName)).toEqual(["renamed.zip"]);
  });

  test("随机增删改之后与扫一遍全表相同", async () => {
    const roll = dice(11);
    const store = await open(Array.from({ length: 200 }, (_, index) => randomTask(index, roll)));
    const core = store.fake.core();
    const { queues } = store.session.current().data;
    const scanned = (queueId: string) => {
      const tasks = core.snapshot.daemon.tasks.filter((task) => (task.queueId || MAIN_QUEUE_ID) === queueId);
      const waiting = tasks.filter(({ status }) => status === TASK_STATUS.pending || status === TASK_STATUS.paused);
      const unfinished = tasks.filter(({ status }) => status !== TASK_STATUS.completed).length;
      return [{ total: tasks.length, unfinished }, names(waiting)];
    };
    let next = 200;
    for (let round = 0; round < 60; round += 1) {
      const events = Array.from({ length: 1 + roll(6) }, (): DaemonEvent => {
        const { tasks } = core.snapshot.daemon;
        const { taskId } = tasks[roll(tasks.length)];
        if (roll(4) === 0) return { type: "tasksDeleted", data: { taskIds: [taskId] } };
        return { type: "taskChanged", data: randomTask(roll(3) === 0 ? next++ : Number(taskId.slice(1)), roll) };
      });
      core.daemon(...events);
      for (const queueId of QUEUES) {
        expect([queues.count(queueId), names(queues.startable(queueId))]).toEqual(scanned(queueId));
      }
    }
  });

  test("找有没有符合条件的：只换了队列也更新，其他任务的进度不更新", async () => {
    const running = sampleTask({ taskId: "run", status: TASK_STATUS.downloading, totalBytes: 100 });
    const store = await open([running, paused("a", { queueId: "q1" })]);
    const core = store.fake.core();
    const { queues } = store.session.current().data;
    const inMain = (): boolean => queues.someStartable(({ queueId }) => queueId === MAIN_QUEUE_ID);
    const updates = countUpdates(inMain);

    core.daemon({ type: "taskChanged", data: { ...running, downloadedBytes: 50 } });
    expect([updates(), inMain()]).toEqual([0, false]);
    core.daemon({ type: "taskChanged", data: paused("a", { queueId: MAIN_QUEUE_ID }) });
    expect([updates(), inMain()]).toEqual([1, true]);
    core.daemon({ type: "engine", data: { type: "tasksSnapshot", tasks: [running] } });
    expect([updates(), inMain()]).toEqual([2, false]);
  });

  test("整表换过、数目没变时名单也会更新", async () => {
    const store = await open([paused("a"), paused("b")]);
    const { queues } = store.session.current().data;
    const updates = countUpdates(() => queues.startable(MAIN_QUEUE_ID));
    const tasks = [paused("c"), paused("d")];
    store.fake.core().daemon({ type: "engine", data: { type: "tasksSnapshot", tasks } });
    expect([updates(), names(queues.startable(MAIN_QUEUE_ID))]).toEqual([1, ["c", "d"]]);
  });
});
