// 重新同步：新表并进旧表，结果与从头载入相同，没有变过的不更新。
import { describe, expect, test } from "nsh/test";
import type { WireItem } from "../../bridge";
import { createFakeHost } from "../../bridge";
import type { AgentSnapshot, TaskDto } from "../../shared/protocol";
import { TASK_STATUS } from "../../shared/protocol";
import type { TestStore } from "./harness";
import { countUpdates, storeOn, withClock } from "./harness";
import type { Roll } from "./randomTasks";
import { dice, outline, randomTask } from "./randomTasks";

/** 每 `n` 个里约有一个。 */
const NEVER = 1e9;
const ALL = 1;

const withTasks = (snapshot: AgentSnapshot, tasks: TaskDto[]): AgentSnapshot => {
  const queuePositions = tasks
    .filter(({ status }) => status === TASK_STATUS.pending)
    .map(({ taskId, queueOrder }, index) => ({ taskId, position: index + 1, order: queueOrder }));
  return { ...snapshot, daemon: { ...snapshot.daemon, tasks, queuePositions } };
};

function world(count: number, roll: Roll): AgentSnapshot {
  const { snapshot } = createFakeHost().core();
  const [group] = snapshot.daemon.groups;
  const groups = ["g1", "g2"].map((groupId) => ({ ...group, groupId, name: groupId }));
  const tasks = Array.from({ length: count }, (_, index) => randomTask(index, roll));
  return withTasks({ ...snapshot, daemon: { ...snapshot.daemon, groups } }, tasks);
}

let created = 10_000;

/** 断线期间主机上的改动：约 `drop` 分之一的任务消失，`change` 分之一变过，另外新增几个。 */
function edited(snapshot: AgentSnapshot, roll: Roll, drop: number, change: number): AgentSnapshot {
  const tasks = snapshot.daemon.tasks
    .filter(() => roll(drop) !== 0)
    .map((task) => (roll(change) === 0 ? randomTask(Number(task.taskId.slice(1)), roll) : task));
  for (let added = roll(9); added > 0; added -= 1) tasks.push(randomTask((created += 1), roll));
  return withTasks(snapshot, tasks);
}

async function open(snapshot: AgentSnapshot): Promise<TestStore> {
  const store = storeOn();
  store.fake.core().replace(snapshot);
  await store.session.start();
  store.downloads.follow(() => true);
  store.downloads.setOrder({ groupBy: "status", sortKey: "name", sortDir: "asc" });
  return store;
}

/** 界面能读到的结果。传输名单的先后取决于何时开始，只比成员。 */
function shown({ session, downloads }: TestStore) {
  const { data } = session.current();
  const { tasks = [], queuePositions } = data.current?.daemon ?? {};
  return {
    phase: session.phase(),
    tasks: tasks.map((task) => JSON.stringify(task)).sort(),
    queuePositions,
    members: ["g1", "g2", "gone"].map((groupId) => data.groupTaskIds(groupId)),
    groups: ["g1", "g2", "gone"].map((groupId) => downloads.group(groupId)),
    counts: (["all", "incomplete", "completed", "failed", "seeding"] as const).map((status) => downloads.count(status)),
    transfers: [...data.transfers.ids()].sort(),
    rows: outline(downloads.history()),
  };
}

describe("重新同步", () => {
  // 一批带全的小表，与分页到达的大表。
  for (const count of [300, 1300]) {
    test(`断线期间没有变化，界面一处也不更新（${count} 个任务）`, () =>
      withClock(async (clock) => {
        const store = await open(world(count, dice(3)));
        // 大表的列表分段整理，等首次整理完再开始计数。
        await clock.advance(5000);
        const { data } = store.session.current();
        const { downloads } = store;
        const updates = countUpdates(() => [
          data.daemonField("tasks"),
          data.daemonField("queuePositions"),
          data.daemonField("groups"),
          data.agentField("preferences"),
          data.task("t7"),
          data.groupTaskIds("g1"),
          data.transfers.ids(),
          downloads.history(),
          downloads.panel(),
          downloads.count("all"),
          downloads.group("g1"),
        ]);
        store.fake.core().disconnect();
        expect(store.session.phase()).toBe("stale");
        store.fake.core().reconnect();
        await clock.advance(5000);
        expect([store.session.phase(), updates()]).toEqual(["ready", 0]);
      }));
  }

  test("只更新变过的任务，其余沿用原来的对象", async () => {
    const store = await open(world(1300, dice(3)));
    const { data } = store.session.current();
    const core = store.fake.core();
    const kept = data.peekTask("t7");
    const [changed, others] = [countUpdates(() => data.task("t900")), countUpdates(() => data.task("t7"))];
    const tasks = core.snapshot.daemon.tasks.map((task) =>
      task.taskId === "t900" ? { ...task, fileName: "renamed.zip" } : task,
    );
    core.replace(withTasks(core.snapshot, tasks));
    expect([data.task("t900")?.fileName, changed(), others()]).toEqual(["renamed.zip", 1, 0]);
    expect(data.peekTask("t7") === kept).toBe(true);
  });

  test("随机增删改之后与从头载入的结果一致", () =>
    withClock(async (clock) => {
      const roll = dice(5);
      const store = await open(world(1300, roll));
      const core = store.fake.core();
      const rounds = [
        [200, 200],
        [NEVER, ALL],
        [4, 4],
        [NEVER, 50],
        [ALL, NEVER],
        [3, 2],
      ];
      for (const [drop, change] of rounds) {
        core.disconnect();
        core.replace(edited(core.snapshot, roll, drop, change));
        await clock.advance(5000);
        const fresh = await open(core.snapshot);
        await clock.advance(5000);
        expect(shown(store)).toEqual(shown(fresh));
      }
    }));

  test("收页途中断线或又来新快照，不丢不重", () =>
    withClock(async (clock) => {
      const roll = dice(9);
      /** 一份快照的各批：先是头，再是各页。 */
      const batchesOf = (snapshot: AgentSnapshot): WireItem[][] => {
        const core = createFakeHost().core();
        core.replace(snapshot);
        return core.attachBatches();
      };
      for (const received of [1, 2, 3]) {
        for (const drops of [false, true]) {
          const store = await open(world(1600, roll));
          const core = store.fake.core();
          const { data } = store.session.current();
          const before = core.snapshot.daemon.tasks;
          const abandoned = edited(core.snapshot, roll, 5, ALL);
          for (const batch of batchesOf(abandoned).slice(0, received)) core.send(batch);
          if (drops) core.disconnect();
          expect(store.session.phase()).toBe(drops ? "stale" : "syncing");
          expect(before.filter(({ taskId }) => data.peekTask(taskId) === undefined)).toEqual([]);

          core.replace(edited(abandoned, roll, 5, 5));
          await clock.advance(5000);
          const fresh = await open(core.snapshot);
          await clock.advance(5000);
          expect(shown(store)).toEqual(shown(fresh));
        }
      }
    }));
});
