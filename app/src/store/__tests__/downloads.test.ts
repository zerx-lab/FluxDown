import { describe, expect, test } from "nsh/test";
import { sampleTask } from "../../bridge/fake/samples";
import { localKey, remoteKey, taskIdOfKey } from "../../shared/downloads";
import type { JsonValue, RemoteTaskDto, TaskDto } from "../../shared/protocol";
import { TASK_STATUS } from "../../shared/protocol";
import type { HistoryRow } from "../historyList";
import type { TestStore } from "./harness";
import { countUpdates, storeOn, withClock } from "./harness";

/** 主机上只有给定的任务，列表保持更新。 */
async function listing(tasks: readonly TaskDto[]): Promise<TestStore> {
  const store = storeOn();
  const core = store.fake.core();
  const { snapshot } = core;
  core.replace({ ...snapshot, remoteTasks: [], daemon: { ...snapshot.daemon, tasks: [...tasks], groups: [] } });
  await store.session.start();
  store.downloads.follow(() => true);
  return store;
}

const done = (taskId: string, createdAt: number, completedAt: number): TaskDto =>
  sampleTask({
    taskId,
    fileName: `${taskId}.zip`,
    status: TASK_STATUS.completed,
    createdAt: String(createdAt),
    completedAt: String(completedAt),
  });

const paused = (taskId: string, createdAt: number): TaskDto =>
  sampleTask({ taskId, fileName: `${taskId}.zip`, status: TASK_STATUS.paused, createdAt: String(createdAt) });

const rows = ({ downloads }: TestStore): HistoryRow[] => [...downloads.history()];

const ids = (store: TestStore): string[] =>
  rows(store).flatMap((row) => (row.type === "task" ? [taskIdOfKey(row.key)] : []));

describe("历史的顺序", () => {
  const tasks = [paused("p1", 900), done("a", 100, 500), done("c", 200, 500), done("b", 200, 500), done("z", 50, 700)];

  test("按完成时间：没有的恒在最后；相同的新建在前，再按 id", async () => {
    const store = await listing([...tasks, paused("p2", 950)]);
    store.downloads.setOrder({ groupBy: "none" });
    expect(ids(store)).toEqual(["z", "b", "c", "a", "p2", "p1"]);
    store.downloads.setOrder({ sortDir: "asc" });
    expect(ids(store)).toEqual(["b", "c", "a", "z", "p2", "p1"]);
  });

  test("两秒内不因内容变化重排，到点后补上", () =>
    withClock(async (clock) => {
      const store = await listing(tasks);
      store.downloads.setOrder({ groupBy: "none", sortKey: "name", sortDir: "asc" });
      expect(ids(store)).toEqual(["a", "b", "c", "p1", "z"]);
      await store.session.rpc.daemon.task.rename({ taskId: "a", fileName: "y.zip" });
      expect(ids(store)).toEqual(["a", "b", "c", "p1", "z"]);
      await clock.advance(1999);
      expect(ids(store)).toEqual(["a", "b", "c", "p1", "z"]);
      await clock.advance(1);
      expect(ids(store)).toEqual(["b", "c", "p1", "a", "z"]);
    }));

  test("手指按住期间不重排，抬起后补上", () =>
    withClock(async (clock) => {
      const store = await listing(tasks);
      store.downloads.setOrder({ groupBy: "none", sortKey: "name", sortDir: "asc" });
      await clock.advance(5000);
      store.downloads.hold(true);
      await store.session.rpc.daemon.task.rename({ taskId: "a", fileName: "y.zip" });
      await clock.advance(5000);
      expect(ids(store)).toEqual(["a", "b", "c", "p1", "z"]);
      store.downloads.hold(false);
      expect(ids(store)).toEqual(["b", "c", "p1", "a", "z"]);
    }));
});

describe("传输中与历史", () => {
  test("传输中的任务不在历史里，进度不动历史", async () => {
    const store = storeOn();
    await store.session.start();
    store.downloads.follow(() => true);
    store.downloads.setOrder({ groupBy: "none" });
    expect(ids(store).includes("t-stream")).toBe(false);
    store.fake.core().advance(1000);
    const updates = countUpdates(() => store.downloads.history());
    store.fake.core().advance(1000);
    expect(updates()).toBe(0);
  });

  test("完成后在面板原位停一会再落到第一行；两秒内又完成的一起等到点，不先落在别处", () =>
    withClock(async (clock) => {
      const store = storeOn();
      await store.session.start();
      const { downloads } = store;
      downloads.follow(() => true);
      downloads.setOrder({ groupBy: "none" });
      const core = store.fake.core();
      await clock.advance(5000);
      core.advance(1000);
      expect(downloads.panel()).toEqual(["t-iso", "t-stream", "t-preparing"]);

      core.speeds.set("t-iso", Number.MAX_SAFE_INTEGER);
      core.advance(1000);
      await clock.advance(599);
      expect([downloads.panel()[0], ids(store).includes("t-iso")]).toEqual(["t-iso", false]);
      const updates = countUpdates(() => [downloads.panel(), downloads.history()]);
      await clock.advance(1);
      expect([downloads.panel().includes("t-iso"), ids(store)[0], updates()]).toEqual([false, "t-iso", 1]);

      core.speeds.set("t-preparing", Number.MAX_SAFE_INTEGER);
      core.advance(1000);
      await clock.advance(1000);
      expect([downloads.panel(), ids(store).includes("t-preparing")]).toEqual([["t-stream", "t-preparing"], false]);
      await store.session.rpc.daemon.task.pause({ taskId: "t-stream" });
      expect([downloads.panel(), ids(store).includes("t-stream")]).toEqual([["t-preparing"], true]);
      await clock.advance(1000);
      expect([downloads.panel(), ids(store).slice(0, 2)]).toEqual([[], ["t-preparing", "t-iso"]]);
    }));

  test("手指按住时完成的留在面板，抬起后落下；重新同步之后不经过面板", () =>
    withClock(async (clock) => {
      const store = storeOn();
      await store.session.start();
      const { downloads } = store;
      downloads.follow(() => true);
      const core = store.fake.core();
      await clock.advance(5000);
      downloads.hold(true);
      core.speeds.set("t-iso", Number.MAX_SAFE_INTEGER);
      core.advance(1000);
      await clock.advance(9000);
      expect(downloads.panel().includes("t-iso")).toBe(true);
      downloads.hold(false);
      expect([downloads.panel().includes("t-iso"), ids(store).includes("t-iso")]).toEqual([false, true]);

      const { snapshot } = core;
      const tasks = snapshot.daemon.tasks.map((task) =>
        task.taskId === "t-stream" ? { ...task, status: TASK_STATUS.completed, completedAt: "1" } : task,
      );
      core.replace({ ...snapshot, daemon: { ...snapshot.daemon, tasks } });
      expect([downloads.panel().includes("t-stream"), ids(store).includes("t-stream")]).toEqual([false, true]);
    }));

  /** 其他设备上有 70 个任务，前 `active` 个一直在下载；期间本机完成了一个。 */
  const finishBesideRemote = (active: number): Promise<void> =>
    withClock(async (clock) => {
      const remote = (index: number, downloadedBytes: number): RemoteTaskDto => ({
        id: `r${index}`,
        fromDevice: "phone",
        toDevice: "nas",
        url: `https://files.example.com/${index}.zip`,
        saveDir: null,
        fileName: `remote-${index}.zip`,
        status: index < active ? "downloading" : "completed",
        totalBytes: 1000,
        downloadedBytes,
        speed: 1,
        progress: downloadedBytes / 1000,
        error: null,
        createdAt: "100",
        updatedAt: String(100 + downloadedBytes),
      });
      const store = storeOn();
      const core = store.fake.core();
      /** 主机每秒推来整份名单。 */
      const push = (second: number): void => {
        const data = Array.from({ length: 70 }, (_, index) => remote(index, index < active ? second : 1000));
        core.push({ type: "remoteTasksChanged", data });
      };
      push(1);
      await store.session.start();
      const { downloads } = store;
      downloads.follow(() => true);
      await clock.advance(5000);
      const last = countUpdates(() => downloads.view(remoteKey("r69")));
      core.speeds.set("t-iso", Number.MAX_SAFE_INTEGER);
      core.advance(1000);
      expect([downloads.panel().includes("t-iso"), ids(store).includes("t-iso")]).toEqual([true, false]);
      for (let second = 2; second <= 4; second += 1) {
        push(second);
        await clock.advance(1000);
      }
      expect([downloads.panel().includes("t-iso"), ids(store).includes("t-iso")]).toEqual([false, true]);
      expect([downloads.view(remoteKey("r0"))?.downloadedBytes, last()]).toEqual([4, active === 70 ? 3 : 0]);
    });

  test("其他设备的一个任务一直在下载时，本机完成的照常落进历史，其余的行不更新", () => finishBesideRemote(1));
  test("其他设备的 70 个任务都在下载时也一样", () => finishBesideRemote(70));

  test("默认按日期分组，折叠后只留标题", async () => {
    const store = storeOn();
    await store.session.start();
    store.downloads.follow(() => true);
    const buckets = () => rows(store).flatMap((row) => (row.type === "bucket" ? [row.key] : []));
    expect(store.downloads.history().headers.map((index) => rows(store)[index]?.key)).toEqual(buckets());
    expect(buckets()[0]).toBe("date:today");
    expect(buckets().at(-1)).toBe("date:older");
    const before = store.downloads.history().length;
    store.downloads.toggleBucket("date:older");
    expect(buckets().at(-1)).toBe("date:older");
    expect(store.downloads.history().length < before).toBe(true);
  });

  test("任务组合成一行，汇总不受筛选影响", async () => {
    const store = storeOn();
    await store.session.start();
    store.downloads.follow(() => true);
    const groups = () => rows(store).filter((row) => row.type === "group");
    expect(groups().length).toBe(1);
    const total = store.session.current().data.groupTaskIds("g-trip").length;
    expect(store.downloads.group("g-trip")?.total).toBe(total);
    store.downloads.setFilters({ status: "failed" });
    expect(store.downloads.group("g-trip")?.total).toBe(total);
    expect(ids(store)).toEqual(["t-failed"]);
  });
});

describe("筛选与搜索", () => {
  test("「未完成」含已暂停的，不含失败的；数量同口径", async () => {
    const waiting = sampleTask({ taskId: "waiting", status: TASK_STATUS.pending });
    const failed = sampleTask({ taskId: "failed", status: TASK_STATUS.error });
    const store = await listing([done("d", 1, 2), paused("p", 1), waiting, failed]);
    store.downloads.setFilters({ status: "incomplete" });
    expect(ids(store).sort()).toEqual(["p", "waiting"]);
    expect([store.downloads.count("incomplete"), store.downloads.count("paused")]).toEqual([2, 1]);
  });

  test("改别的偏好不重排", async () => {
    const store = await listing([done("d", 1, 2), paused("p", 1)]);
    const core = store.fake.core();
    const categories = [{ id: "docs", name: "Docs", extensions: ["zip"], position: 0 }];
    const change = (values: Record<string, JsonValue>): void =>
      core.push({ type: "preferencesChanged", data: { revision: 9, values: { custom_categories: categories, ...values } } });
    change({});
    const updates = countUpdates(() => store.downloads.history());
    change({ "appearance.theme": "dark" });
    expect(updates()).toBe(0);
  });

  test("任务表收满之前说明还在整理", async () => {
    const store = storeOn();
    const core = store.fake.core();
    store.downloads.follow(() => true);
    expect(store.downloads.loading()).toBe(true);
    await store.session.start();
    expect(store.downloads.loading()).toBe(false);
    const { snapshot } = core;
    core.replace({ ...snapshot, daemon: { ...snapshot.daemon, tasks: [], taskTotal: 900 } });
    expect([store.downloads.loading(), ids(store).length > 0]).toEqual([false, true]);

    store.fake.core("nas").replace({ ...snapshot, daemon: { ...snapshot.daemon, tasks: [], taskTotal: 900 } });
    await store.session.switchTo("nas");
    expect([store.downloads.loading(), store.downloads.history().length]).toEqual([true, 0]);
  });

  test("换主机后只保留状态筛选", async () => {
    const store = storeOn();
    await store.session.start();
    store.downloads.follow(() => true);
    store.downloads.setFilters({ status: "paused", queueId: "q-night" });
    expect(ids(store)).toEqual(["t-paused"]);
    await store.session.switchTo("nas");
    expect(store.downloads.filters()).toEqual({
      status: "paused",
      category: null,
      queueId: null,
      tag: null,
      deviceId: null,
    });
  });

  test("搜索不受筛选影响，数量有上限", async () => {
    const store = await listing([done("report-1", 1, 2), done("report-2", 2, 3), paused("notes", 3)]);
    store.downloads.setFilters({ status: "paused" });
    expect(store.downloads.search(" REPORT ", 10)).toEqual([localKey("report-2"), localKey("report-1")]);
    expect(store.downloads.search("report", 1)).toEqual([localKey("report-2")]);
    expect(store.downloads.search("  ", 10)).toEqual([]);
  });

  test("看不见时换了主机，不留着上一台的列表", async () => {
    const store = storeOn();
    await store.session.start();
    store.downloads.follow(() => store.prefs.get("test.visible", true));
    void store.prefs.set("test.visible", false);
    await store.session.switchTo("nas");
    expect([store.downloads.loading(), store.downloads.history().length]).toEqual([true, 0]);
    void store.prefs.set("test.visible", true);
    expect([store.downloads.loading(), store.downloads.history().length > 0]).toEqual([false, true]);
  });

  test("看不见时跟上重新同步；期间完成的任务再看见时不经过面板", async () => {
    const store = storeOn();
    await store.session.start();
    store.downloads.follow(() => store.prefs.get("test.visible", true));
    void store.prefs.set("test.visible", false);
    const core = store.fake.core();
    const { snapshot } = core;
    const without = (gone: string): TaskDto[] => snapshot.daemon.tasks.filter(({ taskId }) => taskId !== gone);
    core.replace({ ...snapshot, daemon: { ...snapshot.daemon, tasks: without("t-photo") } });
    expect(ids(store).includes("t-photo")).toBe(false);

    const running = store.session.current().data.peekTask("t-iso") as TaskDto;
    core.daemon({ type: "taskChanged", data: { ...running, status: TASK_STATUS.completed, completedAt: "1" } });
    expect(store.downloads.panel().includes("t-iso")).toBe(true);
    void store.prefs.set("test.visible", true);
    expect([store.downloads.panel().includes("t-iso"), ids(store).includes("t-iso")]).toEqual([false, true]);
  });
  test("看不见时不计算，再看见时补上", async () => {
    const store = storeOn();
    await store.session.start();
    store.downloads.follow(() => store.prefs.get("test.visible", true));
    void store.prefs.set("test.visible", false);
    const updates = countUpdates(() => store.downloads.count("completed"));
    await store.session.rpc.daemon.task.delete({ taskId: "t-photo", deleteFiles: false });
    expect(updates()).toBe(0);
    void store.prefs.set("test.visible", true);
    expect(updates()).toBe(1);
    expect(ids(store).includes("t-photo")).toBe(false);
  });
});
