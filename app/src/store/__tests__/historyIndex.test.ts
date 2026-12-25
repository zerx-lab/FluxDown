import { describe, expect, test } from "nsh/test";
import { createFakeHost } from "../../bridge";
import { sampleTask } from "../../bridge/fake/samples";
import type { DownloadTaskView } from "../../shared/downloads";
import {
  buildLocalView,
  buildVisibleRows,
  categoriesFromPreference,
  CategoryIndex,
  compareViews,
  groupRowKey,
  isSeeding,
  localKey,
  sourceSite,
  STATE_RANK,
} from "../../shared/downloads";
import type { DaemonEvent, GroupDto, TaskDto } from "../../shared/protocol";
import type { DownloadFilters, DownloadOrder } from "../downloadOptions";
import { NO_FILTERS, SORT_DIRS, SORT_KEY_OPTIONS, STATUS_STATES } from "../downloadOptions";
import type { IndexInput } from "../historyIndex";
import { HistoryIndex } from "../historyIndex";
import { dice, outline, randomTask } from "./randomTasks";

const NONE: ReadonlySet<string> = new Set();
const never = (): boolean => false;
const categories = new CategoryIndex(categoriesFromPreference(undefined));

/** 一台有 `count` 个随机任务的主机，外加远端任务与两个任务组。 */
function world(count: number, seed: number) {
  const roll = dice(seed);
  const core = createFakeHost().core();
  const { snapshot } = core;
  const [sample] = snapshot.daemon.groups;
  const groups: GroupDto[] = [
    { ...sample, groupId: "g1", name: "Trip", createdAt: "1020" },
    { ...sample, groupId: "g2", name: "", createdAt: "" },
  ];
  const tasks = Array.from({ length: count }, (_, index) => randomTask(index, roll));
  core.replace({ ...snapshot, daemon: { ...snapshot.daemon, tasks, groups } });
  const input = (
    order: Partial<DownloadOrder> = {},
    filters: Partial<DownloadFilters> = {},
    rest: Partial<IndexInput> = {},
  ): IndexInput => {
    const { daemon } = core.snapshot;
    const recipe = {
      ...NO_FILTERS,
      ...filters,
      ...({ groupBy: "none", sortKey: "completed_at", sortDir: "desc" } as const),
      ...order,
      categories,
      groups: daemon.groups,
      queues: daemon.queues,
      language: "en",
      today: "",
    };
    return { tasks: daemon.tasks, remote: REMOTE, panel: [], recipe, holding: false, held: false, ...rest };
  };
  return { core, roll, input };
}

const REMOTE: readonly DownloadTaskView[] = [0, 1, 2].map((index): DownloadTaskView => {
  const task = sampleTask({ taskId: `r${index}`, fileName: `remote${index}.zip`, createdAt: String(1010 + index) });
  const view = buildLocalView(task, null, false, null, undefined, false);
  return { ...view, key: `r:r${index}`, source: "remote", toDevice: "pc", dto: undefined, groupId: "" };
});

function arranged(input: IndexInput): HistoryIndex {
  const index = new HistoryIndex();
  index.update(input, never);
  return index;
}

/** 同样的输入按网页端的规则排出来的行。 */
function reference({ tasks, remote, panel, recipe }: IndexInput): string[] {
  const { status, category, queueId, deviceId, groups, groupBy, sortKey, sortDir } = recipe;
  const known = new Set(groups.map((group) => group.groupId));
  const views = [...tasks.map((task) => buildLocalView(task, null, false, null, undefined, false)), ...remote];
  const compare = (left: DownloadTaskView, right: DownloadTaskView): number =>
    compareViews({ sort_key: sortKey, sort_dir: sortDir }, left, right);
  const rows = views
    .filter((view) => {
      if (view.source === "local" && panel.includes(view.taskId) && !known.has(view.groupId)) return false;
      if (!(status === "seeding" ? isSeeding(view) : STATUS_STATES[status].includes(view.state))) return false;
      if (queueId !== null && (view.source === "remote" || view.queueId !== queueId)) return false;
      if (deviceId !== null && (view.source === "remote" ? view.toDevice : "local") !== deviceId) return false;
      return category === null || categories.matches(category, view);
    })
    .sort(compare)
    .map((view) => ({ type: "task" as const, key: view.key, view }));
  const bucketOf = (view: DownloadTaskView) => {
    if (groupBy === "status") return { key: `status:${view.state}`, label: "", order: STATE_RANK[view.state] };
    const site = sourceSite(view);
    return { key: `site:${site}`, label: site, order: site === "" ? 1 : 0 };
  };
  const visible = buildVisibleRows({
    rows,
    groups,
    compare,
    bucketOf: groupBy === "none" ? null : bucketOf,
    collapsedBuckets: NONE,
    expanded: NONE,
    dirCollapsed: NONE,
    searching: false,
  });
  return visible.rows.map((row) => {
    if (row.type === "bucket") return `# ${row.key} ${row.count}`;
    return row.type === "group" ? `${row.key} ${row.orderedKeys().join()}` : row.key;
  });
}

/** 改掉前 100 个任务；一次变这么多会整份重排。 */
function changeMany({ core }: ReturnType<typeof world>, change: Partial<TaskDto>): void {
  const data = core.snapshot.daemon.tasks.slice(0, 100).map((task) => ({ ...task, ...change }));
  core.daemon({ type: "tasksChanged", data });
}

/** 随机改一批任务：新增、删除、改状态与名称。 */
function shuffle({ core, roll }: ReturnType<typeof world>, next: () => number): void {
  const events = Array.from({ length: 1 + roll(5) }, (): DaemonEvent => {
    const { tasks } = core.snapshot.daemon;
    const victim = tasks[roll(tasks.length)];
    switch (roll(4)) {
      case 0:
        return { type: "taskChanged", data: randomTask(next(), roll) };
      case 1:
        return { type: "tasksDeleted", data: { taskIds: [victim.taskId] } };
      default: {
        const index = Number(victim.taskId.slice(1));
        return { type: "taskChanged", data: randomTask(index, roll) };
      }
    }
  });
  core.daemon(...events);
}

describe("整理", () => {
  test("整份重排后先后没变，不算换了位置；批量添加也不算", () => {
    const host = world(300, 4);
    const index = arranged(host.input());
    const before = outline(index.list(NONE));
    changeMany(host, { url: "https://mirror.example/file.zip" });
    index.update(host.input(), never);
    expect([outline(index.list(NONE)), index.moves]).toEqual([before, 0]);
    const added = Array.from({ length: 100 }, (_, at) => randomTask(1000 + at, host.roll, { groupId: "" }));
    host.core.daemon({ type: "tasksChanged", data: added });
    index.update(host.input(), never);
    expect([outline(index.list(NONE)).length > before.length, index.moves]).toEqual([true, 0]);
    changeMany(host, { fileName: "same.zip" });
    index.update(host.input({ sortKey: "name" }), never);
    const { moves } = index;
    changeMany(host, { fileName: "zzz.zip" });
    index.update(host.input({ sortKey: "name" }), never);
    expect([moves, index.moves]).toEqual([1, 2]);
  });
  test("排序、归组、分组与筛选同网页端", () => {
    const { input } = world(200, 7);
    const filters: Partial<DownloadFilters>[] = [
      {},
      { status: "incomplete" },
      { status: "seeding" },
      { category: "video" },
      { queueId: "q1" },
      { deviceId: "pc" },
    ];
    for (const sortKey of SORT_KEY_OPTIONS) {
      for (const sortDir of SORT_DIRS) {
        for (const groupBy of ["none", "status", "site"] as const) {
          const given = input({ sortKey, sortDir, groupBy }, filters[0], { panel: ["t1", "t2", "t3"] });
          expect(outline(arranged(given).list(NONE))).toEqual(reference(given));
        }
      }
    }
    for (const filter of filters) {
      const given = input({ groupBy: "status" }, filter);
      expect(outline(arranged(given).list(NONE))).toEqual(reference(given));
    }
  });

  test("逐批跟上变化，结果与从头整理相同；变化区间准确", () => {
    for (const [seed, groupBy] of [[1, "none"], [2, "status"], [3, "site"], [4, "queue"], [5, "type"]] as const) {
      const host = world(60, seed);
      let last = 60;
      const index = new HistoryIndex();
      index.update(host.input({ groupBy }), never);
      let list = index.list(NONE);
      for (let round = 0; round < 80; round += 1) {
        shuffle(host, () => last++);
        const panel = host.core.snapshot.daemon.tasks.filter((task) => task.status === 1).map((task) => task.taskId);
        const given = host.input({ groupBy }, {}, { panel });
        expect(index.update(given, never)).toBe(true);
        const next = index.list(NONE);
        const fresh = arranged(given);
        expect(outline(next)).toEqual(outline(fresh.list(NONE)));
        expect([index.counts, index.tally("g1")]).toEqual([fresh.counts, fresh.tally("g1")]);

        const keys = [...list].map((row) => row.key);
        const [at, removed, inserted] = next.spliceFrom?.(list) ?? [0, 0, 0];
        const after = [...next].map((row) => row.key);
        keys.splice(at, removed, ...after.slice(at, at + inserted));
        expect(keys).toEqual(after);
        expect(after.map((_, position) => next.at(position).key)).toEqual(after);
        list = next;
      }
    }
  });

  test("只有进度变化时不换列表", () => {
    const { core, input } = world(50, 4);
    core.daemon({ type: "taskChanged", data: randomTask(900, dice(9), { status: 1, groupId: "", totalBytes: 9e9 }) });
    const index = arranged(input());
    const { version } = index;
    core.advance(1000);
    core.speeds.clear();
    const panel = core.snapshot.daemon.tasks.filter((task) => task.status === 1).map((task) => task.taskId);
    index.update(input({}, {}, { panel }), never);
    const settled = index.version;
    core.advance(1000);
    index.update(input({}, {}, { panel }), never);
    expect(settled > version).toBe(true);
    expect(index.version).toBe(settled);
  });
});

describe("分段", () => {
  test("做完之前沿用上一份；期间的变化与改过的条件都算在内", () => {
    const host = world(1500, 5);
    const index = new HistoryIndex();
    const always = (): boolean => true;
    let calls = 0;
    const run = (given: () => IndexInput, meanwhile: (call: number) => void = () => {}): void => {
      for (let call = 0; !index.update(given(), always); call += 1) {
        calls += 1;
        meanwhile(call);
      }
    };
    run(() => host.input());
    expect(calls > 20).toBe(true);
    const before = outline(index.list(NONE));
    expect(before).toEqual(outline(arranged(host.input()).list(NONE)));

    let order: Partial<DownloadOrder> = { sortKey: "name" };
    run(
      () => host.input(order),
      (call) => {
        expect(outline(index.list(NONE))).toEqual(before);
        if (call === 5) host.core.daemon({ type: "tasksDeleted", data: { taskIds: ["t3", "t4"] } });
        if (call === 10) order = { sortKey: "size", groupBy: "status" };
      },
    );
    expect(outline(index.list(NONE))).toEqual(outline(arranged(host.input(order)).list(NONE)));
  });

  test("重新同步后消失的任务不留下", () => {
    const { core, input } = world(40, 6);
    const index = arranged(input());
    const { snapshot } = core;
    const tasks = snapshot.daemon.tasks.slice(10).map((task) => ({ ...task }));
    core.replace({ ...snapshot, daemon: { ...snapshot.daemon, tasks } });
    index.update(input(), never);
    expect(outline(index.list(NONE))).toEqual(outline(arranged(input()).list(NONE)));
    expect(index.counts).toEqual(arranged(input()).counts);
  });
});

describe("保持期", () => {
  const rename = (task: TaskDto, fileName: string): DaemonEvent => ({ type: "taskChanged", data: { ...task, fileName } });

  test("换位置等着，增删立即生效", () => {
    const { core, input } = world(0, 1);
    const task = (taskId: string, fileName: string): TaskDto => sampleTask({ taskId, fileName, status: 2 });
    core.daemon({ type: "tasksChanged", data: [task("a", "a"), task("b", "b"), task("c", "c")] });
    const order = { sortKey: "name", sortDir: "asc" } as const;
    const local = (holding: boolean): IndexInput => input(order, { deviceId: "local" }, { holding });
    const index = arranged(local(false));
    core.daemon(rename(core.task("a"), "z"), { type: "tasksDeleted", data: { taskIds: ["b"] } });
    core.daemon({ type: "taskChanged", data: task("d", "d") });
    index.update(local(true), never);
    expect(outline(index.list(NONE))).toEqual(["a", "c", "d"].map(localKey));
    expect(index.waiting).toBe(true);
    index.update(local(false), never);
    expect(outline(index.list(NONE))).toEqual(["c", "d", "a"].map(localKey));
    expect(index.waiting).toBe(false);
  });

  test("手指按住时大批变化也等抬起", () => {
    const { core, input } = world(300, 2);
    const index = arranged(input());
    const before = outline(index.list(NONE));
    core.daemon({ type: "tasksDeleted", data: { taskIds: Array.from({ length: 100 }, (_, at) => `t${at}`) } });
    index.update(input({}, {}, { holding: true, held: true }), never);
    expect([outline(index.list(NONE)), index.waiting]).toEqual([before, true]);
    index.update(input(), never);
    expect(outline(index.list(NONE))).toEqual(outline(arranged(input()).list(NONE)));
    expect(outline(index.list(NONE)).some((row) => row.startsWith(groupRowKey("g1")))).toBe(true);
  });
});
