// 任务命令：发往哪台主机、处理哪些任务、没有处理的怎样说明。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import { createFakeHost } from "../../../bridge/fake/host";
import type { DaemonSnapshot, RemoteTaskDto, TaskDto } from "../../../shared/protocol";
import { MAIN_QUEUE_ID, SEEDING_STATUS, TASK_STATUS } from "../../../shared/protocol";
import { openUnqueued, type Shell } from "../../../shell/__tests__/harness";
import { answer, numbered, openDownloads, openMenu, type Screen, setTasks } from "./harness";

const OK = { ok: true };
const MAGNET = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a";
const BT_OFF = "BitTorrent 已关闭，请先在设置里启用";
const RECREATE = "用原链接新建";
const REDOWNLOAD = "session.redownloadTask";
const RESUME = "daemon.task.resume";
const RESUME_MANY = "daemon.task.resumeMany";

const paused = (index: number, patch: Partial<TaskDto> = {}): TaskDto =>
  numbered(index, { status: TASK_STATUS.paused, completedAt: "", ...patch });

function setDaemon(core: FakeCore, patch: Partial<DaemonSnapshot>): void {
  core.replace({ ...core.snapshot, daemon: { ...core.snapshot.daemon, ...patch } });
}

function turnOff(core: FakeCore, key: "bt_enabled" | "bt_seed_enabled"): void {
  const { revision, values } = core.snapshot.daemon.config;
  setDaemon(core, { config: { revision: revision + 1, values: { ...values, [key]: "false" } } });
}

/** 改一个任务并推送。 */
function patchTask(core: FakeCore, taskId: string, patch: Partial<TaskDto>): void {
  const task = core.snapshot.daemon.tasks.find((item) => item.taskId === taskId)!;
  core.daemon({ type: "taskChanged", data: { ...task, ...patch } });
}

/** 关掉打开着的菜单。 */
async function closeMenu({ app }: Shell): Promise<void> {
  await app.back();
  await app.waitFor("选择", { state: "gone" });
}

/** 长按第一行进入多选，再点选其余的行。 */
async function pick(screen: Screen, first: string, ...rest: string[]): Promise<void> {
  await openMenu(screen, `id:row-l:${first}`);
  await screen.app.press("选择");
  await screen.app.waitFor("id:picked-actions");
  for (const taskId of rest) await screen.app.press(`id:pick-l:${taskId}`);
}

/** 打开右上角的菜单，返回里面的文字。 */
async function pageMenu({ app }: Screen): Promise<string[]> {
  const before = app.texts().length;
  await app.press("id:open-more");
  await app.waitFor("管理队列");
  return app.texts().slice(before);
}

const swipeRight = ({ app }: Screen, taskId: string): Promise<void> =>
  app.drag(`id:row-l:${taskId}`, { x: 160 }, { hold: 200 });

describe("做种", () => {
  test("完整版：右滑停止做种，停下后右滑继续做种，菜单里是同一项", async () => {
    const screen = await openDownloads({
      before: (core) => setTasks(core, [numbered(0, { url: MAGNET, seedingStatus: SEEDING_STATUS.seeding })]),
    });
    const { app, core, fake } = screen;
    core.respond("daemon.task.pause", () => {
      patchTask(core, "n-0", { seedingStatus: SEEDING_STATUS.userStopped });
      return OK;
    });
    const seeding = await openMenu(screen, "id:row-l:n-0");
    expect([seeding.includes("停止做种"), seeding.includes("暂停")]).toEqual([true, false]);
    await closeMenu(screen);
    await swipeRight(screen, "n-0");
    await app.waitUntil(() => fake.argsOf("daemon.task.pause").length === 1);
    expect(fake.argsOf("daemon.task.pause")).toEqual([{ taskId: "n-0" }]);

    const stopped = await openMenu(screen, "id:row-l:n-0");
    expect([stopped.includes("继续做种"), stopped.includes("继续")]).toEqual([true, false]);
    await closeMenu(screen);
    await swipeRight(screen, "n-0");
    await app.waitUntil(() => fake.argsOf(RESUME).length === 1);
    expect(fake.argsOf(RESUME)).toEqual([{ taskId: "n-0" }]);
  });

  /** 主机上一个在下载、一个在做种、一个做种已停下。 */
  const seedingHost = (core: FakeCore): void =>
    setTasks(core, [
      numbered(0, { status: TASK_STATUS.downloading, completedAt: "", totalBytes: 1e12 }),
      numbered(1, { url: MAGNET, seedingStatus: SEEDING_STATUS.seeding }),
      numbered(2, { url: MAGNET, seedingStatus: SEEDING_STATUS.userStopped }),
    ]);

  test("完整版：传输面板写出上传速度", async () => {
    const screen = await openDownloads({ currentId: "nas", before: seedingHost });
    screen.core.advance(1000);
    await screen.until("个任务 · ");
    expect(screen.app.texts().find((text) => text.startsWith("1 个任务"))).toContain("上传 ");
  });

  test("商店版：连着在做种的主机，菜单、右滑与传输面板都不提做种", async () => {
    const screen = await openDownloads({ currentId: "nas", params: { flavor: "store" }, before: seedingHost });
    const { app, core, fake } = screen;
    core.advance(1000);
    await screen.until("1 个任务");
    const shown = [...app.texts()];
    for (const taskId of ["n-1", "n-2"]) {
      shown.push(...(await openMenu(screen, `id:row-l:${taskId}`)));
      await closeMenu(screen);
      await swipeRight(screen, taskId);
    }
    expect(shown.filter((text) => /做种|上传/.test(text))).toEqual([]);
    expect([...fake.argsOf("daemon.task.pause"), ...fake.argsOf(RESUME)]).toEqual([]);
  });
});

describe("主机关掉了 BT", () => {
  test("BT 任务的继续与重新下载停用并写明原因，其他任务照常", async () => {
    const screen = await openDownloads({
      before: (core) => {
        setTasks(core, [paused(0, { url: MAGNET }), numbered(1, { url: MAGNET }), paused(2)]);
        turnOff(core, "bt_enabled");
      },
    });
    const menus: Record<string, boolean> = {};
    for (const taskId of ["n-0", "n-1", "n-2"]) {
      menus[taskId] = (await openMenu(screen, `id:row-l:${taskId}`)).includes(BT_OFF);
      await closeMenu(screen);
    }
    expect(menus).toEqual({ "n-0": true, "n-1": true, "n-2": false });
    // 滑动时没有地方写原因，松手后提示。
    await swipeRight(screen, "n-0");
    await screen.until(BT_OFF);
    await swipeRight(screen, "n-2");
    await screen.app.waitUntil(() => screen.fake.argsOf(RESUME).length > 0);
    expect(screen.fake.argsOf(RESUME)).toEqual([{ taskId: "n-2" }]);
  });

  test("成批继续先排除 BT 任务，写明继续了几个、跳过几个与原因，并留在多选里", async () => {
    const screen = await openDownloads({
      before: (core) => {
        setTasks(core, [paused(0, { url: MAGNET }), paused(1), paused(2)]);
        turnOff(core, "bt_enabled");
      },
    });
    await pick(screen, "n-0", "n-1", "n-2");
    await screen.app.press("id:picked-resume");
    await screen.until(`已继续 2 个任务，跳过 1 个：${BT_OFF}`);
    expect(screen.fake.argsOf(RESUME_MANY)).toEqual([{ taskIds: ["n-1", "n-2"] }]);
    expect(screen.app.shows("id:picked-actions")).toBe(true);
  });
});

test("表单提交的下载确认后逐个继续，其余仍一次发出", async () => {
  const form = { requestMethod: "POST" };
  const screen = await openDownloads({
    before: (core) => setTasks(core, [paused(0), paused(1), paused(2, form), paused(3, form)]),
  });
  const dialogs = answer(screen, "仍要重试");
  await pick(screen, "n-0", "n-1", "n-2", "n-3");
  await screen.app.press("id:picked-resume");
  await screen.until("已继续 4 个任务");
  expect(dialogs.map(({ title }) => title)).toEqual(["重新提交 POST 请求？"]);
  expect(screen.fake.argsOf(RESUME_MANY)).toEqual([{ taskIds: ["n-0", "n-1"] }]);
  expect(screen.fake.argsOf(RESUME)).toEqual([{ taskId: "n-2" }, { taskId: "n-3" }]);
});

test("继续整个任务组：有表单提交的成员时先确认，由这边逐个继续", async () => {
  const screen = await openDownloads({ before: (core) => patchTask(core, "t-group-3", { requestMethod: "POST" }) });
  const dialogs = answer(screen, "仍要重试");
  await openMenu(screen, "id:row-g:g-trip");
  await screen.app.press("继续");
  await screen.app.waitUntil(() => screen.fake.argsOf(RESUME).length > 0);
  expect(dialogs).toHaveLength(1);
  expect(screen.fake.argsOf(RESUME)).toEqual([{ taskId: "t-group-3" }]);
  expect(screen.fake.argsOf("daemon.group.resume")).toEqual([]);
});

describe("重新下载", () => {
  /** 从菜单里重新下载一个任务。 */
  async function redownload(screen: Screen, taskId: string): Promise<void> {
    await openMenu(screen, `id:row-l:${taskId}`);
    await screen.app.press("重新下载");
  }

  test("只在会丢掉文件或半成品时才问", async () => {
    const failed = { status: TASK_STATUS.error, completedAt: "", errorMessage: "HTTP 403 Forbidden" };
    const screen = await openDownloads({
      before: (core) =>
        setTasks(core, [
          numbered(0, { fileMissing: true }),
          numbered(1, { ...failed, downloadedBytes: 0 }),
          numbered(2, { ...failed, downloadedBytes: 512 }),
          numbered(3),
        ]),
    });
    const { app, core, fake } = screen;
    // 不真的建出新任务，行都留在原处。
    core.respond(REDOWNLOAD, () => ({ taskId: "n-9" }));
    const dialogs = answer(screen, "取消");
    const sent = () => fake.argsOf<{ taskId: string }>(REDOWNLOAD).map(({ taskId }) => taskId);
    await redownload(screen, "n-0");
    await app.waitUntil(() => sent().length === 1);
    await redownload(screen, "n-1");
    await app.waitUntil(() => sent().length === 2);
    expect(dialogs).toEqual([]);
    await redownload(screen, "n-2");
    await app.waitUntil(() => dialogs.length === 1);
    await redownload(screen, "n-3");
    await app.waitUntil(() => dialogs.length === 2);
    expect(sent()).toEqual(["n-0", "n-1"]);
  });

  const NO_SPACE = new BridgeError("invalidArgument", "no space left on device");

  /** 点「重新下载」，主机处理期间执行 `meanwhile`，然后以 `error` 失败。 */
  async function failWhile(
    screen: Screen,
    taskId: string,
    error: BridgeError,
    meanwhile: () => void | Promise<void>,
  ): Promise<void> {
    const { app, fake } = screen;
    const sent = fake.argsOf(REDOWNLOAD).length;
    fake.fail(REDOWNLOAD, error);
    const release = fake.hold(REDOWNLOAD);
    await redownload(screen, taskId);
    await app.waitUntil(() => fake.argsOf(REDOWNLOAD).length > sent);
    await meanwhile();
    release();
  }

  /** 旧主机：先删掉原任务，随后的新建失败。`created` 是其实已经建好的那个。 */
  const loseTask = (screen: Screen, taskId: string, created: TaskDto[] = []): Promise<void> =>
    failWhile(screen, taskId, NO_SPACE, () => {
      screen.core.daemon({ type: "tasksDeleted", data: { taskIds: [taskId] } }, { type: "tasksChanged", data: created });
      return screen.app.waitFor(`id:row-l:${taskId}`, { state: "gone" });
    });

  test("没成功而原任务已不在：可以用原链接新建", async () => {
    const originUrl = "https://share.example.com/s/original";
    const screen = await openDownloads({
      before: (core) => setTasks(core, [numbered(0, { fileMissing: true, originUrl }), numbered(1)]),
    });
    await loseTask(screen, "n-0");
    await screen.until("「文件-0.bin」没能重新下载，原来的任务也不在了");
    expect(screen.says("这项内容没有被接受")).toBe(true);
    await screen.app.press(RECREATE);
    await screen.until(`"text":"${originUrl}"`);
  });

  test("主机删掉原任务后断了线：重新连上才知道，同样可以用原链接新建", async () => {
    const url = "https://download.example.com/lost.bin";
    const screen = await openDownloads({
      currentId: "nas",
      before: (core) => setTasks(core, [numbered(0, { fileMissing: true, url }), numbered(1)]),
    });
    const { app, core, until } = screen;
    await failWhile(screen, "n-0", new BridgeError("unavailable", "connection closed"), () => core.disconnect());
    await until("与「书房 NAS」的连接中断，不确定有没有生效。");
    expect([app.shows("id:row-l:n-0"), app.shows(RECREATE)]).toEqual([true, false]);
    setTasks(core, [numbered(1)]);
    await until("「文件-0.bin」没能重新下载，原来的任务也不在了：没有收到「书房 NAS」的答复");
    await app.press(RECREATE);
    await until(`"text":"${url}"`);
  });

  test("没成功而原任务还在，或同一个链接已经在列表里：只说明原因", async () => {
    const screen = await openDownloads({
      before: (core) => setTasks(core, [numbered(0, { fileMissing: true }), numbered(1, { fileMissing: true })]),
    });
    const { app, core } = screen;
    await failWhile(screen, "n-0", NO_SPACE, () => {});
    await screen.until("这项内容没有被接受");
    expect(app.shows(RECREATE)).toBe(false);
    await app.waitUntil(() => !screen.says("这项内容没有被接受"));

    const { url } = core.snapshot.daemon.tasks.find(({ taskId }) => taskId === "n-1")!;
    await loseTask(screen, "n-1", [numbered(9, { url })]);
    await screen.until("这项内容没有被接受");
    expect(app.shows(RECREATE)).toBe(false);
  });
});

describe("插件解析失败", () => {
  const METHOD = "daemon.plugin.ignoreRetry";
  const failed = (index: number, errorMessage: string): TaskDto =>
    numbered(index, { status: TASK_STATUS.error, completedAt: "", errorMessage });

  test("紧跟在「重试」后面；确认后才跳过插件，取消就不发，别的失败没有这一项", async () => {
    const screen = await openDownloads({
      before: (core) => setTasks(core, [failed(0, "[插件] 解析失败"), failed(1, "HTTP 403")]),
    });
    const { app, core, fake } = screen;
    core.respond(METHOD, () => OK);
    expect(await openMenu(screen, "id:row-l:n-1")).not.toContain("忽略插件重试");
    await closeMenu(screen);

    const menu = await openMenu(screen, "id:row-l:n-0");
    expect(menu[menu.indexOf("重试") + 1]).toBe("忽略插件重试");
    answer(screen, "取消");
    await app.press("忽略插件重试");
    expect(fake.argsOf(METHOD)).toEqual([]);

    await openMenu(screen, "id:row-l:n-0");
    answer(screen, "忽略插件重试");
    await app.press("忽略插件重试");
    await app.waitUntil(() => fake.argsOf(METHOD).length > 0);
    expect(fake.argsOf(METHOD)).toEqual([{ taskId: "n-0" }]);
  });
});

describe("确认期间换了主机", () => {
  const CASES: { name: string; method: string; task?: Partial<TaskDto>; act: (shell: Shell) => Promise<void> }[] = [
    {
      name: "清除已完成任务",
      method: "daemon.task.deleteMany",
      act: async ({ app }) => {
        await app.press("id:open-more");
        await app.waitFor("清除已完成任务");
        await app.press("清除已完成任务");
      },
    },
    {
      name: "重新下载",
      method: REDOWNLOAD,
      act: async (shell) => {
        await openMenu(shell, "id:row-l:n-0");
        await shell.app.press("重新下载");
      },
    },
    {
      name: "重新提交表单",
      method: RESUME,
      task: { status: TASK_STATUS.paused, completedAt: "", requestMethod: "POST" },
      act: async (shell) => {
        await openMenu(shell, "id:row-l:n-0");
        await shell.app.press("继续");
      },
    },
    {
      name: "忽略插件重试",
      method: "daemon.plugin.ignoreRetry",
      task: { status: TASK_STATUS.error, completedAt: "", errorMessage: "[插件] 解析失败" },
      act: async (shell) => {
        await openMenu(shell, "id:row-l:n-0");
        await shell.app.press("忽略插件重试");
      },
    },
  ];

  interface OnNas extends Shell {
    /** 换回本机；旧会话关闭后完成。 */
    leaveNas(): Promise<void>;
    /** 本机收到的协议方法。 */
    received: string[];
  }

  /** 在 NAS 上打开。推送不排队：要在确认框开着时换主机。 */
  async function openOnNas(task: Partial<TaskDto> = {}): Promise<OnNas> {
    const fake = createFakeHost({ currentId: "nas" });
    setTasks(fake.core("nas"), [numbered(0, task)]);
    const received: string[] = [];
    const local = fake.core();
    const invoke = local.invoke.bind(local);
    local.invoke = (method, params) => {
      received.push(method);
      return invoke(method, params);
    };
    const close = fake.handlers["session.close"];
    const left = new Promise<void>((resolve) => {
      fake.handlers["session.close"] = async (args) => {
        const result = await close(args);
        resolve();
        return result;
      };
    });
    const shell = await openUnqueued(fake, "./fixtures/downloads.tsx");
    const { app } = shell;
    // `waitFor` 会一直占着应用，等的推送反而送不进去。
    await app.waitUntil(() => app.shows("id:row-l:n-0"));
    const leaveNas = () => {
      // 送达要等界面静止，也就是确认框关闭以后，所以不等它。
      app.host.send("test.switchHost", "local").catch(() => {});
      return left;
    };
    return { ...shell, leaveNas, received };
  }

  for (const { name, method, task, act } of CASES) {
    test(`${name}：不发给新主机，并说明没有发到原来那台`, async () => {
      const shell = await openOnNas(task);
      const { app, fake, leaveNas, received, until } = shell;
      // 确认框开着时每来一次推送都会再问一遍同一个框，只换一次主机。
      let answering: Promise<string> | undefined;
      app.onDialog(({ buttons }) => (answering ??= leaveNas().then(() => buttons.find((button) => button !== "取消")!)));
      await act(shell);
      await until("没有连上「书房 NAS」，这次操作没有发出。");
      expect(received).not.toContain(method);
      expect(fake.argsOf(method)).toEqual([]);
    });
  }
});

describe("全部恢复与全部暂停", () => {
  /** 「稍后下载」停着。 */
  function stopLater(core: FakeCore): void {
    const [sample] = core.snapshot.daemon.queues;
    setDaemon(core, { queues: [{ ...sample!, queueId: "later", name: "Later", isRunning: false }] });
  }

  const remote = (id: string, status: RemoteTaskDto["status"]): RemoteTaskDto => ({
    id,
    fromDevice: "phone",
    toDevice: "nas",
    url: `https://files.example.com/${id}.zip`,
    saveDir: null,
    fileName: `${id}.zip`,
    status,
    totalBytes: 1000,
    downloadedBytes: 10,
    speed: 0,
    progress: 0.01,
    error: null,
    createdAt: "100",
    updatedAt: "110",
  });

  test("主机这两条命令都管不到的任务，不让它们出现", async () => {
    const screen = await openDownloads({
      before: (core) => {
        setTasks(core, [paused(0, { queueId: "later" }), paused(1, { requestMethod: "POST" })]);
        stopLater(core);
        core.replace({ ...core.snapshot, remoteTasks: [remote("r-paused", "paused"), remote("r-active", "downloading")] });
      },
    });
    await screen.app.waitFor("id:row-r:r-paused");
    const stopped = await pageMenu(screen);
    expect([stopped.includes("全部恢复"), stopped.includes("全部暂停")]).toEqual([false, false]);
    await screen.app.back();
    await screen.app.waitFor("管理队列", { state: "gone" });
    // 已暂停的个数、队列都没有变，只有任务换了队列。
    patchTask(screen.core, "n-0", { queueId: MAIN_QUEUE_ID });
    expect(await pageMenu(screen)).toContain("全部恢复");
  });

  test("从搜索里全部暂停：只有做种的任务时写明停下了几个，什么都没有时也说明", async () => {
    const screen = await openDownloads({
      before: (core) => setTasks(core, [numbered(0, { url: MAGNET, seedingStatus: SEEDING_STATUS.seeding }), numbered(1)]),
    });
    screen.core.respond("daemon.task.pauseAll", () => {
      patchTask(screen.core, "n-0", { seedingStatus: SEEDING_STATUS.userStopped });
      return OK;
    });
    await screen.app.host.send("test.command", "pauseAll");
    await screen.until("已暂停 1 个任务");
    await screen.app.host.send("test.command", "pauseAll");
    await screen.until("没有正在下载或等待的任务");
  });

  test("从搜索里全部暂停：列表不在眼前，写明停下了几个", async () => {
    const screen = await openDownloads({
      before: (core) =>
        setTasks(core, [
          numbered(0, { status: TASK_STATUS.downloading, completedAt: "" }),
          numbered(1, { status: TASK_STATUS.pending, completedAt: "" }),
          paused(2),
        ]),
    });
    screen.core.respond("daemon.task.pauseAll", () => OK);
    await screen.app.host.send("test.command", "pauseAll");
    await screen.until("已暂停 2 个任务");
  });

  /** 三个已暂停；四个停下的做种里，引擎只恢复用户停下、文件还在的两个。 */
  const stopped = (index: number, patch: Partial<TaskDto> = {}): TaskDto =>
    numbered(index, { url: MAGNET, seedingStatus: SEEDING_STATUS.userStopped, ...patch });
  const seeds = [stopped(3), stopped(4), stopped(5, { fileMissing: true }), stopped(6, { seedingStatus: SEEDING_STATUS.ratioReached })];
  const withSeeds = (core: FakeCore): void => {
    setTasks(core, [paused(0), paused(1), paused(2), ...seeds]);
    core.respond("daemon.task.resumeAll", () => OK);
  };

  test("用户停下的做种随之重新开始，写明几个；关掉自动做种时不提", async () => {
    const screen = await openDownloads({ before: withSeeds });
    await screen.app.host.send("test.command", "resumeAll");
    await screen.until("已继续 3 个任务，2 个恢复做种");
    setTasks(screen.core, seeds);
    await screen.app.host.send("test.command", "resumeAll");
    await screen.until("2 个任务恢复做种");
    turnOff(screen.core, "bt_seed_enabled");
    await screen.app.host.send("test.command", "resumeAll");
    await screen.until("没有已暂停的任务");
  });

  test("商店版：全部恢复的结果里不提做种", async () => {
    const screen = await openDownloads({ currentId: "nas", params: { flavor: "store" }, before: withSeeds });
    await screen.app.host.send("test.command", "resumeAll");
    await screen.until("已继续 3 个任务");
    expect(screen.says("做种")).toBe(false);
  });

  test("还有没恢复的，写明几个、因为哪个队列停着", async () => {
    const screen = await openDownloads({
      before: (core) => {
        setTasks(core, [paused(0), paused(1, { queueId: "later" }), paused(2, { queueId: "later" })]);
        stopLater(core);
      },
    });
    screen.core.respond("daemon.task.resumeAll", () => {
      patchTask(screen.core, "n-0", { status: TASK_STATUS.downloading });
      return OK;
    });
    await pageMenu(screen);
    await screen.app.press("全部恢复");
    await screen.until("已继续 1 个任务，跳过 2 个：队列「稍后下载」已停止");
    expect(screen.fake.argsOf("daemon.task.resumeAll")).toHaveLength(1);
  });
});
