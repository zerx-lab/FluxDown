import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge/error";
import { sampleTask } from "../../../bridge/fake/samples";
import { dayRuns, lastOrder, orderKey, overrun, parseTime, type PendingOrders, waitingTasks } from "../model";
import { openQueues, queue } from "./harness";

const nightly = { scheduleEnabled: true, scheduleStart: "23:00", scheduleStop: "07:00" };

describe("规则", () => {
  test("跨午夜的排期只在次日未选中时提示，并找到真正停止的日子", () => {
    expect(overrun({ ...nightly, scheduleDays: 127 })).toBeNull();
    // 周一到周五：周五 23:00 启动，周六的停止不执行，要到周一。
    expect(overrun({ ...nightly, scheduleDays: 0b0011111 })).toEqual({ start: 4, stop: 0 });
    // 只选周日：周日启动，下一个周日才停。
    expect(overrun({ ...nightly, scheduleDays: 0b1000000 })).toEqual({ start: 6, stop: 6 });
    expect(overrun({ ...nightly, scheduleStop: "23:30", scheduleDays: 1 })).toBeNull();
  });

  test("协议的 0 是每天；时刻拒绝越界", () => {
    expect(dayRuns(0)).toEqual([[0, 6]]);
    expect(dayRuns(0b1010011)).toEqual([[0, 1], [4, 4], [6, 6]]);
    expect([parseTime("00:00"), parseTime("23:59"), parseTime("24:00"), parseTime("")]).toEqual([0, 1439, null, null]);
  });

  test("停止的队列把已暂停的任务也算作等待，并按保存的顺序排", () => {
    const tasks = [
      sampleTask({ taskId: "a", status: 2, queueId: "q", queueOrder: 2 }),
      sampleTask({ taskId: "b", status: 0, queueId: "q", queueOrder: 1 }),
    ];
    const ids = (isRunning: boolean) => waitingTasks(tasks, queue("q", 0, { isRunning }), [], new Map()).map((task) => task.taskId);
    expect(ids(false)).toEqual(["b", "a"]);
    expect(ids(true)).toEqual(["b"]);
  });

  test("提交的顺序逐个任务作废：主机推送了其中一个，其余仍按提交的排", () => {
    const tasks = ["a", "b", "c"].map((taskId, index) => sampleTask({ taskId, status: 2, queueId: "q", queueOrder: index + 1 }));
    const pending: PendingOrders = new Map(
      ["c", "b", "a"].map((taskId, index) => [orderKey("q", taskId), { before: 3 - index, order: index + 1, manual: true }]),
    );
    const ids = (list: typeof tasks) => waitingTasks(list, queue("q", 0, { isRunning: false }), [], pending).map((task) => task.taskId);
    expect(ids(tasks)).toEqual(["c", "b", "a"]);
    // c 移出又移回，主机给了新的顺序号。
    expect(ids(tasks.map((task) => (task.taskId === "c" ? { ...task, queueOrder: 4 } : task)))).toEqual(["b", "a", "c"]);
    expect(lastOrder(tasks, "q", pending)).toBe(3);
  });
});

describe("队列页", () => {
  test("新建后进入它的设置；重名与空名说明原因", async () => {
    const { app, fake, says } = await openQueues();
    await app.press("打开队列");
    await app.waitFor("id:queue-create");
    await app.press("id:queue-create");
    await app.waitFor("id:queue-name");
    await app.submit("id:queue-name");
    await app.waitUntil(() => says("队列名称不能为空"));
    await app.type("id:queue-name", "夜间");
    await app.submit("id:queue-name");
    await app.waitUntil(() => says("已有同名的队列"));
    expect(fake.argsOf("daemon.queue.create")).toHaveLength(0);
    await app.type("id:queue-name", "二");
    await app.submit("id:queue-name");
    await app.waitFor("id:queue-order");
    expect(fake.argsOf<{ name: string }>("daemon.queue.create")[0].name).toBe("夜间二");
  });

  test("新建进行中不能划走，也就不会事后跳进队列页", async () => {
    const { app, hold } = await openQueues();
    const create = hold("daemon.queue.create");
    await app.press("打开队列");
    await app.waitFor("id:queue-create");
    await app.press("id:queue-create");
    await app.waitFor("id:queue-name");
    await app.type("id:queue-name", "周末");
    await app.submit("id:queue-name");
    await app.waitUntil(create.arrived);
    await app.back();
    await app.wait(600);
    expect(app.shows("id:queue-name")).toBe(true);
    create.release();
    await app.waitFor("id:queue-order");
    await app.waitFor("id:queue-name", { state: "gone" });
  });

  test("切换主机完成时新建面板随旧主机关闭，不会建到新主机上", async () => {
    const { app, fake } = await openQueues();
    const connect = fake.hold("session.open");
    await app.press("换主机");
    await app.press("打开队列");
    await app.waitFor("id:queue-create");
    await app.press("id:queue-create");
    await app.waitFor("id:queue-name");
    connect();
    await app.waitFor("id:queue-name", { state: "gone", timeout: 5000 });
    expect(fake.argsOf("daemon.queue.create")).toHaveLength(0);
  });

  test("队列名写到一半就返回：先问，选继续编辑后内容还在", async () => {
    const { app, fake } = await openQueues();
    const asked: string[] = [];
    app.onDialog((dialog) => {
      asked.push(dialog.message ?? "");
      return "继续编辑";
    });
    await app.press("打开队列");
    await app.waitFor("id:queue-create");
    await app.press("id:queue-create");
    await app.waitFor("id:queue-name");
    await app.type("id:queue-name", "周末");
    await app.back();
    await app.waitUntil(() => asked.length === 1);
    expect(asked[0]).toContain("填写的内容不会保留");
    await app.submit("id:queue-name");
    await app.waitFor("id:queue-order");
    expect(fake.argsOf<{ name: string }>("daemon.queue.create")[0].name).toBe("周末");
  });

  test("启停请求没有回来之前不能再按一次", async () => {
    const { app, hold } = await openQueues();
    const start = hold("daemon.queue.start");
    await app.press("打开夜间");
    await app.waitFor("id:queue-toggle");
    await app.press("id:queue-toggle");
    await app.waitUntil(start.arrived);
    expect(app.enabled("id:queue-toggle")).toBe(false);
    start.release();
    await app.waitUntil(() => app.enabled("id:queue-toggle"));
  });

  test("并发从 0 起调，0 说明仍受主机合计约束", async () => {
    const { app, says, queues } = await openQueues();
    await app.press("打开夜间");
    await app.waitUntil(() => says("仍受主机合计最多 5 个的约束"));
    await app.press("label:增加 最大同时下载数");
    await app.waitUntil(() => queues()[2].maxConcurrent === 1);
    await app.press("label:减少 最大同时下载数");
    await app.waitUntil(() => queues()[2].maxConcurrent === 0);
    expect(app.enabled("label:减少 最大同时下载数")).toBe(false);
  });

  test("限速填到一半就返回，仍然保存", async () => {
    const { app, queues } = await openQueues({ night: { maxConcurrent: 3 } });
    await app.press("打开夜间");
    await app.waitFor("id:queue-speed");
    await app.type("id:queue-speed", "2");
    await app.back();
    await app.waitUntil(() => queues()[2].speedLimitKbps === 2048);
    expect(queues()[2].maxConcurrent).toBe(3);
  });

  test("定时先放草稿：两个时刻与星期一次提交，写清效果，不清掉其他字段", async () => {
    const { app, fake, until, queues } = await openQueues({ night: { speedLimitKbps: 2048 } });
    const pick = async (edge: string, hour: number) => {
      await app.press(`id:schedule-${edge}`);
      await app.waitFor(`id:hour-${hour}`);
      await app.press(`id:hour-${hour}`);
      await app.press("id:minute-0");
      await app.press("id:time-set");
      await app.waitFor("id:time-set", { state: "gone" });
    };
    await app.press("打开夜间");
    await app.waitFor("id:schedule-toggle");
    await app.press("id:schedule-toggle");
    await until("至少填写启动或停止时间之一");
    await pick("start", 1);
    await until("每天 01:00 启动，不会自动停止");
    await pick("stop", 6);
    await until("每天 01:00 启动，06:00 停止");
    await pick("start", 23);
    await until("每天 23:00 启动，次日 06:00 停止");
    await app.press("id:schedule-day-6");
    expect(fake.argsOf("daemon.queue.schedule")).toHaveLength(0);
    await app.press("id:schedule-save");
    await app.waitFor("id:schedule-save", { state: "gone" });
    expect(fake.argsOf("daemon.queue.schedule")).toEqual([
      { queueId: "q-night", enabled: true, startTime: "23:00", stopTime: "06:00", days: 0b0111111 },
    ]);
    expect(queues()[2].speedLimitKbps).toBe(2048);
  });

  test("定时保存失败时草稿还在", async () => {
    const { app, fake, until, queues } = await openQueues({ night: nightly });
    await app.press("打开夜间");
    await app.waitFor("id:schedule-day-6");
    await app.press("id:schedule-day-6");
    await app.waitFor("id:schedule-save");
    fake.fail("daemon.queue.schedule", new BridgeError("timeout", "timeout"));
    await app.press("id:schedule-save");
    await app.waitUntil(() => fake.argsOf("daemon.queue.schedule").length === 1);
    await until("周一-六 23:00 启动，次日 07:00 停止");
    expect(queues()[2].scheduleDays).toBe(127);
  });

  for (const [way, width] of [["返回", 390], ["双栏里换到别的页", 1024]] as const) {
    test(`${way}：不询问，提示定时没保存，回来接着改`, async () => {
      const { app, fake, until } = await openQueues({ night: nightly, screen: { width } });
      await app.press("打开夜间");
      await app.waitFor("id:schedule-day-6");
      await app.press("id:schedule-day-6");
      await app.waitFor("id:schedule-save");
      if (way === "返回") await app.back();
      else await app.press("打开主队列");
      await until("队列「夜间」的定时还没有保存");
      await app.press("继续编辑");
      await until("周一-六 23:00 启动，次日 07:00 停止");
      expect(fake.argsOf("daemon.queue.schedule")).toHaveLength(0);
    });
  }

  test("换主机就离开队列页，没写完的改动说明没有保存", async () => {
    const { app, fake, until } = await openQueues({ screen: { width: 1024 } });
    await app.press("打开主队列");
    await app.waitFor("id:queue-speed");
    await app.type("id:queue-speed", "2");
    await app.press("换主机");
    await app.waitFor("id:queue-speed", { state: "gone" });
    await until("对队列「主队列」的改动没有保存");
    // 不只是内容变空，页面本身也退出了。
    await app.waitFor("role:header[队列]", { state: "gone" });
    expect(fake.argsOf("daemon.queue.update")).toHaveLength(0);
  });

  test("任务进度更新时，队列列表与队列页都不读整张任务表", async () => {
    const { app, fake } = await openQueues({ waiting: ["甲", "乙"], screen: { width: 1024 } });
    const core = fake.core();
    const progress = async () => {
      await app.press("开始计数");
      for (let step = 1; step <= 5; step += 1) {
        core.daemon({ type: "taskChanged", data: { ...core.task("t-iso"), downloadedBytes: step * 1000 } });
      }
      await app.press("id:table-reads");
    };
    await app.press("打开队列");
    await app.waitFor("id:queue-q-night");
    await progress();
    expect(app.shows("读表次数 0")).toBe(true);
    await app.press("打开夜间");
    await app.waitFor("id:waiting-甲");
    await progress();
    expect(app.shows("读表次数 0")).toBe(true);
  });

  test("最后一个星期不能取消；跨午夜写明次日与停止的日子", async () => {
    const { app, fake, says } = await openQueues({ night: { ...nightly, scheduleDays: 0b0010000 } });
    await app.press("打开夜间");
    await app.waitUntil(() => says("次日 07:00"));
    expect(says("周五 23:00 启动后，要到周五 07:00 才会停止")).toBe(true);
    await app.press("id:schedule-day-4");
    await app.waitUntil(() => says("至少保留一天"));
    expect(app.shows("id:schedule-save")).toBe(false);
    expect(fake.argsOf("daemon.queue.schedule")).toHaveLength(0);
  });

  test("上移与拖动等价：提交完整顺序并立即显示，失败时恢复", async () => {
    const { app, fake } = await openQueues({ waiting: ["甲", "乙", "丙"] });
    const shown = () => app.texts().filter((text) => /^[甲乙丙]\.bin$/.test(text)).join("");
    await app.press("打开夜间");
    await app.waitUntil(() => shown() === "甲.bin乙.bin丙.bin");
    await app.press("label:排序 丙.bin");
    await app.press("上移");
    await app.waitUntil(() => shown() === "甲.bin丙.bin乙.bin");
    const [{ taskIds }] = fake.argsOf<{ taskIds: string[] }>("daemon.queue.reorder");
    expect(taskIds.filter((id) => !id.startsWith("t-"))).toEqual(["甲", "丙", "乙"]);
    expect(taskIds).toContain("t-paused");
    fake.fail("daemon.queue.reorder", new BridgeError("timeout", "timeout"));
    // 上一个菜单退场完才打开下一个，否则屏幕上有两个「上移」。
    await app.waitUntil(() => !app.shows("上移"));
    await app.press("label:排序 乙.bin");
    await app.press("上移");
    await app.waitUntil(() => fake.argsOf("daemon.queue.reorder").length === 2);
    await app.waitUntil(() => shown() === "甲.bin丙.bin乙.bin");
  });

  test("删除前说明任务去向，删除后回到上一页", async () => {
    const { app, fake } = await openQueues({ waiting: ["甲"] });
    const seen: string[] = [];
    app.onDialog((dialog) => {
      seen.push(`${dialog.title} ${dialog.message}`);
      return "删除队列";
    });
    await app.press("打开夜间");
    await app.waitFor("id:queue-menu");
    await app.press("id:queue-menu");
    await app.press("删除队列");
    await app.waitUntil(() => app.shows("打开夜间"));
    expect(seen[0]).toContain("其中 2 个任务会移到主队列");
    expect(fake.argsOf("daemon.queue.delete")).toEqual([{ queueId: "q-night" }]);
  });

  test("主队列没有定时、改名与删除", async () => {
    const { app, says } = await openQueues();
    await app.press("打开主队列");
    await app.waitUntil(() => says("主队列始终运行"));
    expect([app.shows("id:queue-toggle"), app.shows("id:schedule-toggle"), app.shows("id:queue-menu")]).toEqual([false, false, false]);
  });

  test("断线时保留数据，禁用改动", async () => {
    const { app, fake } = await openQueues({ waiting: ["甲", "乙"] });
    await app.press("打开夜间");
    await app.waitFor("id:queue-toggle");
    fake.core().disconnect();
    await app.waitUntil(() => !app.enabled("id:queue-toggle"));
    await app.waitUntil(() => app.texts().some((text) => text.includes("连上之后才能修改")));
    expect(app.shows("id:queue-menu")).toBe(true);
    expect(app.shows("甲.bin")).toBe(true);
    expect(app.shows("label:排序 甲.bin")).toBe(false);
  });
});

describe("移动到队列", () => {
  test("单个：当前队列不能再选，移动后关闭并提示", async () => {
    const { app, fake, says } = await openQueues();
    await app.press("移动一个");
    await app.waitUntil(() => says("当前"));
    await app.press("id:move-to-later");
    await app.waitUntil(() => says("已移动到「稍后下载」"));
    expect(fake.argsOf("daemon.queue.moveTask")).toEqual([{ taskId: "t-failed", queueId: "later" }]);
  });

  test("批量：已在目标队列的跳过，部分失败留在面板里并只重试失败的", async () => {
    const { app, fake, says } = await openQueues();
    await app.press("移动多个");
    await app.waitUntil(() => says("1 个已在这里"));
    fake.fail("daemon.queue.moveTask", new BridgeError("conflict", "edit-busy"));
    await app.press("id:move-to-q-night");
    await app.waitUntil(() => says("1 个任务没有移动"));
    expect(fake.argsOf("daemon.queue.moveTask")).toHaveLength(2);
    await app.press("重试");
    await app.waitUntil(() => says("已移动到「夜间」"));
    expect(fake.argsOf("daemon.queue.moveTask")).toHaveLength(3);
  });

  test("就地新建并移动", async () => {
    const { app, fake, says } = await openQueues();
    await app.press("移动一个");
    await app.waitFor("id:move-create");
    await app.press("id:move-create");
    await app.type("id:move-new-name", "周末");
    await app.submit("id:move-new-name");
    await app.waitUntil(() => says("已移动到「周末」"));
    expect(fake.argsOf("daemon.queue.moveTask")).toEqual([{ taskId: "t-failed", queueId: "q-周末" }]);
  });

  test("移动进行中不能划走，被拒后面板仍在并写明原因", async () => {
    const { app, fake, hold, until } = await openQueues();
    const move = hold("daemon.queue.moveTask");
    fake.fail("daemon.queue.moveTask", new BridgeError("timeout", "timeout"));
    await app.press("移动一个");
    await app.waitFor("id:move-to-later");
    await app.press("id:move-to-later");
    await app.waitUntil(move.arrived);
    await app.back();
    await app.wait(600);
    expect(app.shows("id:move-to-later")).toBe(true);
    move.release();
    await until("1 个任务没有移动");
    await until("「本机」没有及时回应，不确定有没有生效。");
  });

  for (const pushesOrder of [false, true]) {
    test(`移入停止的队列后排在最后（${pushesOrder ? "主机推送新次序" : "旧主机不推送"}）`, async () => {
      const { app, fake, until } = await openQueues({ waiting: ["甲", "乙"], pushesOrder });
      const core = fake.core();
      core.daemon({ type: "taskChanged", data: { ...core.task("t-failed"), fileName: "丙.bin", status: 2, queueOrder: 1, createdAt: "1" } });
      await app.press("移动一个");
      await app.waitFor("id:move-to-q-night");
      await app.press("id:move-to-q-night");
      await until("已移动到「夜间」");
      await app.press("打开夜间");
      await app.waitFor("id:waiting-t-failed");
      expect(app.texts().filter((text) => /^[甲乙丙]\.bin$/.test(text)).at(-1)).toBe("丙.bin");
    });
  }
});
