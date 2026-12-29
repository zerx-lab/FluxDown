import { describe, expect, test } from "nsh/test";
import { sampleSelection } from "../../../bridge/fake/samples";
import { MAIN_QUEUE_ID, TASK_STATUS } from "../../../shared/protocol";
import { MANUAL, numbered, openDownloads, openMenu, setTasks } from "./harness";

const downloading = (index: number) => numbered(index, { status: TASK_STATUS.downloading, totalBytes: 1e12, completedAt: "" });

describe("传输面板", () => {
  test("点速度切换单位：面板与每个任务一起变，并记住选择（#1477）", async () => {
    const { app, core, fake, says, until } = await openDownloads();
    core.advance(1000);
    await until("MB/s");
    expect(app.accessibility("id:total-speed")?.label).toMatch(/^总下载速度 [\d.]+ MB\/s$/);
    await app.press("id:total-speed");
    await until("Mbps");
    expect(says("MB/s")).toBe(false);
    expect(app.accessibility("id:transfer-t-iso")?.description).toContain("Mbps");
    expect(fake.argsOf("prefs.set")).toContainEqual({ values: { "mobile.speed_unit": "bits" } });
  });

  test("超过 4 个收起，展开后全部可见", async () => {
    const { app } = await openDownloads({ before: (core) => setTasks(core, Array.from({ length: 10 }, (_, index) => downloading(index))) });
    const shown = () => app.count("role:progressbar");
    expect(shown()).toBe(4);
    await app.press("还有 6 个正在下载");
    expect(shown()).toBe(10);
    await app.press("收起");
    expect(shown()).toBe(4);
  });

  test("刚建的任务亮一次再退去；它被收起时展开面板", async () => {
    const { app } = await openDownloads({
      ...MANUAL,
      before: (core) => setTasks(core, Array.from({ length: 6 }, (_, index) => downloading(index))),
    });
    const glow = (id: string) => app.viewStyle(`id:created-${id}`)?.opacity;
    expect(app.shows("id:transfer-n-0")).toBe(false);
    // 不按住时钟，一步操作会把动画直接跑完。
    app.clock?.pause();
    await app.host.send("test.created", ["n-0"]);
    await app.clock?.runFor(300);
    expect([app.shows("id:transfer-n-0"), glow("n-0"), glow("n-1")]).toEqual([true, 1, undefined]);
    await app.clock?.runFor(1600);
    expect([app.shows("id:transfer-n-0"), glow("n-0")]).toEqual([true, undefined]);
  });

  test("减少动态效果时，刚建的任务只换底色，不做过渡", async () => {
    const { app } = await openDownloads({
      ...MANUAL,
      open: { ...MANUAL.open, reducedMotion: true },
      before: (core) => setTasks(core, [downloading(0)]),
    });
    await app.host.send("test.created", ["n-0"]);
    await app.clock?.runFor(1500);
    expect(app.viewStyle("id:created-n-0")?.opacity).toBe(1);
    await app.clock?.runFor(200);
    expect(app.count("id:created-n-0")).toBe(0);
  });

  test("已经滚下去时新建任务：回到顶部，看得见它", async () => {
    const { app } = await openDownloads({
      ...MANUAL,
      before: (core) => setTasks(core, Array.from({ length: 200 }, (_, index) => (index === 0 ? downloading(0) : numbered(index)))),
    });
    const top = () => app.layout("id:transfer-n-0")?.y ?? Number.NEGATIVE_INFINITY;
    await app.scroll("id:history", 2000);
    expect(top()).toBeLessThan(0);
    await app.host.send("test.created", ["n-0"]);
    await app.clock?.runFor(1000);
    expect(top()).toBeGreaterThan(0);
  });

  test("没有传输时整块不存在，也不显示 0 B/s", async () => {
    const { app, says } = await openDownloads({ before: (core) => setTasks(core, [numbered(0)]) });
    expect(app.shows("id:transfers")).toBe(false);
    expect(says("B/s")).toBe(false);
  });

  test("手指按在列表上时，完成的任务留在原位；抬起后落进历史", async () => {
    const { app, core } = await openDownloads(MANUAL);
    await app.clock?.runFor(5000);
    await app.touch([{ id: 1, actions: [{ type: "down", target: "id:bucket-date:today" }] }]);
    core.speeds.set("t-iso", Number.MAX_SAFE_INTEGER);
    core.advance(1000);
    await app.clock?.runFor(8000);
    expect([app.shows("id:transfer-t-iso"), app.shows("id:row-l:t-iso")]).toEqual([true, false]);
    await app.touch([{ id: 1, actions: [{ type: "up" }] }]);
    await app.clock?.runFor(3000);
    expect([app.shows("id:transfer-t-iso"), app.shows("id:row-l:t-iso")]).toEqual([false, true]);
  });

  test("引擎在等用户选择时写明，横幅与按钮都能找回选择", async () => {
    const { app, says, until } = await openDownloads({
      before: (core) => {
        core.replace({ ...core.snapshot, daemon: { ...core.snapshot.daemon, pendingSelections: [sampleSelection("t-preparing")] } });
      },
    });
    await until("选择 t-preparing");
    await app.back();
    await app.waitFor("选择 t-preparing", { state: "gone" });
    expect(app.accessibility("id:transfer-t-preparing")?.description).toBe("等你选择下载内容");
    expect(says("「a81f0c」等你选择")).toBe(true);
    await app.press("id:transfer-choose-t-preparing");
    await until("选择 t-preparing");
  });
});

describe("历史", () => {
  test("冷启动停在顶部；不断有任务完成也不滚走", async () => {
    const { app, core } = await openDownloads({
      ...MANUAL,
      before: (core) => {
        const history = Array.from({ length: 3000 }, (_, index) => numbered(index + 10, { createdAt: "1000", completedAt: "1000" }));
        setTasks(core, [downloading(0), downloading(1), downloading(2), ...history]);
      },
    });
    const top = () => app.layout("id:transfers")?.y ?? Number.NaN;
    const before = top();
    expect(before).toBeGreaterThan(0);
    for (const id of ["n-0", "n-1"]) {
      core.speeds.set(id, Number.MAX_SAFE_INTEGER);
      core.advance(1000);
      await app.clock?.runFor(3000);
    }
    expect(top()).toBe(before);
    expect(app.shows("id:row-l:n-1")).toBe(true);
  });

  test("开始传输、上方删除一行时，正在看的行不移动（#1067）", async () => {
    const { app, core } = await openDownloads({
      ...MANUAL,
      before: (core) => setTasks(core, Array.from({ length: 200 }, (_, index) => numbered(index + 10))),
    });
    await app.scroll("id:history", 1500);
    const top = () => app.layout("id:row-l:n-30")?.y ?? Number.NaN;
    const before = top();
    expect(before).toBeGreaterThan(0);
    core.daemon({ type: "taskChanged", data: downloading(0) });
    await app.clock?.runFor(3000);
    expect([app.layout("id:transfers") !== null, top()]).toEqual([true, before]);
    core.daemon({ type: "tasksDeleted", data: { taskIds: ["n-12"] } });
    await app.clock?.runFor(3000);
    expect(top()).toBe(before);
  });

  test("默认显示的筛选只在冷启动时用；之后跟随用户（#667）", async () => {
    const { app, says } = await openDownloads({ params: { prefs: { "ui.downloads.open_status": "incomplete" } } });
    expect([app.shows("id:row-l:t-paused"), app.shows("id:row-l:t-photo")]).toEqual([true, false]);
    await app.press("id:status-completed");
    expect([app.shows("id:row-l:t-paused"), app.shows("id:row-l:t-photo")]).toEqual([false, true]);
    await app.press("role:tab[设置]");
    await app.press("role:tab[下载]");
    expect([says("dataset-2026-q3.tar.zst"), app.shows("id:row-l:t-photo")]).toEqual([false, true]);
  });

  test("默认显示「未完成」但没有这样的任务：说明原因，一步看到全部（#667）", async () => {
    const { app, says } = await openDownloads({
      params: { prefs: { "ui.downloads.open_status": "incomplete" } },
      before: (core) => setTasks(core, [numbered(0)]),
    });
    expect(says("没有未完成的任务")).toBe(true);
    await app.press("查看全部任务");
    await app.waitFor("id:row-l:n-0");
  });

  test("一个任务都没有：给出粘贴链接与添加电脑两个动作", async () => {
    const { app, until } = await openDownloads({ hosts: [], before: (core) => setTasks(core, []) });
    await app.waitFor("添加电脑或 NAS");
    await app.press("粘贴链接");
    await until('"paste":true');
  });

  test("筛选无结果：写出条件，可以一步清除", async () => {
    const { app, says } = await openDownloads({
      before: (core) => {
        const { daemon } = core.snapshot;
        const queues = [...daemon.queues, { ...daemon.queues[0]!, queueId: MAIN_QUEUE_ID, position: 0 }];
        core.replace({ ...core.snapshot, daemon: { ...daemon, queues } });
      },
    });
    await app.press("id:open-filters");
    await app.waitFor("id:queue-q-night");
    await app.press("id:queue-q-night");
    await app.back();
    await app.waitFor("筛选与排序", { state: "gone" });
    expect([app.shows("id:row-l:t-paused"), app.shows("id:row-l:t-photo")]).toEqual([true, false]);
    await app.press("id:status-failed");
    expect(says("失败 · 夜间")).toBe(true);
    await app.scroll("id:history", 400);
    await app.press("清除筛选");
    expect(app.shows("id:row-l:t-photo")).toBe(true);
  });

  test("断线时保留列表，改动主机的动作写明重连后可用，复制仍可用", async () => {
    const screen = await openDownloads();
    const { app, core, fake } = screen;
    core.disconnect();
    await app.waitUntil(() => !app.enabled("id:pause-all"));
    expect(app.shows("id:row-l:t-paused")).toBe(true);
    await app.drag("id:row-l:t-paused", { x: 160 }, { hold: 200 });
    const menu = await openMenu(screen, "id:row-l:t-paused");
    expect(menu).toContain("重新连接后可用");
    await app.press("复制链接");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    expect(fake.argsOf("daemon.task.resume")).toEqual([]);
  });
});
