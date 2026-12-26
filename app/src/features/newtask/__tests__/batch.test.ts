// 多个链接投到一台主机：进度、停止、重发、找回，以及没有添加的回到表单。
import { describe, expect, test } from "nsh/test";
import { BridgeError, type ImportSummary, type ImportUpdate, type PrefValue, type PrefValues } from "../../../bridge";
import type { FakeHost } from "../../../bridge/fake/host";
import { sampleTask } from "../../../bridge/fake/samples";
import { type DaemonCreateTasksParams, METHOD } from "../../../shared/protocol";
import { type Opened, type OpenOptions, openNewTask, openSheet, settle, sheetGone } from "./harness";

const url = (index: number): string => `https://files.example/p/${index}.bin`;
const urls = (count: number): string[] => Array.from({ length: count }, (_, index) => url(index));

/** 填好链接并点「下载」；`hostId` 不是当前主机时先选它。 */
async function submit(links: readonly string[], options: OpenOptions = {}, hostId = "local"): Promise<Opened> {
  const opened = await openNewTask(options);
  await openSheet(opened);
  await opened.app.paste("id:new-input", { text: links.join("\n") });
  if (hostId !== "local") {
    await opened.app.press("id:new-destination");
    await opened.app.press(`id:destination-${hostId}`);
    await opened.app.waitFor("id:destination-sheet", { state: "gone" });
  }
  await settle(opened);
  await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
  await opened.app.press("id:new-start-button");
  return opened;
}

const input = ({ app }: Opened): string | null => app.value("id:new-input");
const batchIds = ({ fake }: Opened): string[] =>
  fake.argsOf<DaemonCreateTasksParams>(METHOD.DAEMON_TASK_CREATE_MANY).map(({ batchId }) => batchId);

async function close(opened: Opened): Promise<void> {
  await opened.app.press("role:button[关闭]");
  await sheetGone(opened);
}

// -- 由核心分批建的导入 --

const ID = "import-1";

const running = (done: number, total: number): ImportUpdate => ({ kind: "progress", progress: { total, done, failed: 0, retry: null } });

const finished = (total: number, unfinished: number[] = [], patch: Partial<ImportSummary> = {}): ImportUpdate => ({
  kind: "finished",
  summary: {
    total,
    succeeded: total - unfinished.length,
    failed: 0,
    notSubmitted: unfinished.length,
    cancelled: false,
    firstError: null,
    unfinished,
    ...patch,
  },
});

/** 登记后停在 0，由测试推进。 */
const importByHand =
  (hostId = "local") =>
  (fake: FakeHost): void => {
    const core = fake.core(hostId);
    core.respond("session.importStart", (raw) => {
      const { batches } = raw as { batches: { items: unknown[] }[] };
      core.updateImport(ID, running(0, batches.flatMap(({ items }) => items).length));
      return { importId: ID };
    });
  };

const addTasks = (fake: FakeHost, hostId: string, links: readonly string[]): void =>
  fake.core(hostId).daemon({ type: "tasksChanged", data: links.map((link) => sampleTask({ taskId: `there-${link}`, url: link })) });

/** 应用重启：主机与存下的偏好还在，内存里的都没有了。 */
function restart({ fake }: Opened, before: (fake: FakeHost) => void): Promise<Opened> {
  const prefs: PrefValues = {};
  for (const { values } of fake.argsOf<{ values: Record<string, PrefValue | null> }>("prefs.set")) {
    for (const [key, value] of Object.entries(values)) {
      if (value === null) delete prefs[key];
      else prefs[key] = value;
    }
  }
  return openNewTask({ params: { prefs }, before });
}

describe("一次放得下的", () => {
  test("200 个链接显示进度；停下时已经送到的照样添加，说明结果", async () => {
    let release = () => {};
    const opened = await submit(urls(200), { before: (fake) => (release = fake.hold(METHOD.DAEMON_TASK_CREATE_MANY)) });
    await opened.until("正在添加 0 / 200");
    await opened.app.press("id:batch-stop");
    await opened.until("正在取消");
    release();
    await sheetGone(opened);
    await opened.until("已添加 200 个任务");
    await opened.until("高亮新任务");
    expect(opened.made()).toBe(200);
    expect(opened.fake.argsOf("session.importStart")).toEqual([]);
  });

  test("停下后主机没有回应：核对下载列表，只放回没有添加的", async () => {
    const opened = await submit(urls(200), { before: (fake) => void fake.hold(METHOD.DAEMON_TASK_CREATE_MANY) });
    await opened.until("正在添加 0 / 200");
    addTasks(opened.fake, "local", urls(198));
    await opened.app.press("id:batch-stop");
    await opened.until("2 个链接没有添加");
    expect(opened.says("已停止添加。\n其余 198 个已在「本机」的下载列表里。")).toBe(true);
    await opened.app.press("id:batch-return");
    expect(input(opened)).toBe(`${url(198)}\n${url(199)}`);
  });

  test("主机换过地址的任务：按提交时的链接认出已经添加", async () => {
    const opened = await submit(urls(2), { before: (fake) => void fake.hold(METHOD.DAEMON_TASK_CREATE_MANY) });
    await opened.until("正在添加 0 / 2");
    const made = sampleTask({ taskId: "there", url: "https://cdn.example/real.bin", originUrl: url(0) });
    opened.fake.core("local").daemon({ type: "tasksChanged", data: [made] });
    await opened.app.press("id:batch-stop");
    await opened.until("1 个链接没有添加");
    await opened.app.press("id:batch-return");
    expect(input(opened)).toBe(url(1));
  });

  test("没有回执时倒计时后用同一编号重发，主机只建一次", async () => {
    const opened = await submit(urls(5), {
      before: (fake) => fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("timeout", "no reply"), 2),
    });
    await opened.until("连接中断，2 秒后重试（1/3）");
    await opened.until("连接中断，1 秒后重试（1/3）");
    // 读屏的说法不跟着倒计时变，否则每秒都会重报一次。
    expect(opened.app.accessibility("id:batch-retry")?.label).toBe("连接中断，2 秒后重试（1/3）");
    await opened.until("连接中断，4 秒后重试（2/3）");
    await sheetGone(opened);
    expect(batchIds(opened).length).toBe(3);
    expect(new Set(batchIds(opened)).size).toBe(1);
    expect(opened.made()).toBe(5);
  });

  test("部分失败：写明原因，放回表单后只提交没有添加的", async () => {
    const refused = new Set([url(1), url(3)]);
    const received: string[][] = [];
    const opened = await submit(urls(5), {
      before: (fake) =>
        fake.core().respond(METHOD.DAEMON_TASK_CREATE_MANY, (raw) => {
          const { items } = raw as DaemonCreateTasksParams;
          received.push(items.map((item) => item.url));
          const results = items.map((item) =>
            refused.has(item.url) ? { error: { code: "invalidArgument", retryable: false } } : { taskId: `t-${item.url}` },
          );
          refused.clear();
          return { results };
        }),
    });
    await opened.until("2 个链接没有添加");
    expect(opened.says("其余 3 个已在「本机」的下载列表里。")).toBe(true);
    await opened.app.press("id:batch-return");
    expect(input(opened)).toBe(`${url(1)}\n${url(3)}`);
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(received).toEqual([urls(5), [url(1), url(3)]]);
  });
});

describe("由核心分批建的", () => {
  test("关掉面板、换主机都不中断，完成后提示并能查看（#915）", async () => {
    const opened = await submit(urls(600), { before: importByHand() });
    const core = opened.fake.core();
    await opened.until("正在添加 0 / 600");
    core.updateImport(ID, running(256, 600));
    await opened.until("正在添加 256 / 600");
    const retry = { attempt: 1, max: 3, delaySecs: 4 };
    core.updateImport(ID, { kind: "progress", progress: { total: 600, done: 256, failed: 0, retry } });
    await opened.until("连接中断，4 秒后重试（1/3）");
    await close(opened);
    opened.fake.emit("open", { target: "downloads", hostId: "nas" });
    await opened.app.waitUntil(() => opened.fake.argsOf("hosts.setCurrent").length > 0);
    await settle(opened);
    expect(opened.fake.sessions("local")).toBe(1);
    core.updateImport(ID, finished(600));
    await opened.until("已在「本机」添加 600 个任务");
    expect(opened.fake.argsOf("session.importAck")).toEqual([{ importId: ID }]);
    await opened.app.waitUntil(() => opened.fake.sessions("local") === 0);
    expect(opened.requests()).toEqual([]);
  });

  test("途中会话结束：另开一条核对，只放回没有添加的", async () => {
    const opened = await submit(urls(600), { before: importByHand("nas") }, "nas");
    await opened.until("正在添加 0 / 600");
    addTasks(opened.fake, "nas", urls(500).slice(1));
    // 迅雷链接、经插件解析的网页：主机换成了真实地址，提交的那个在 originUrl。
    const resolved = sampleTask({ taskId: "resolved", url: "https://cdn.example/real.bin", originUrl: url(0) });
    opened.fake.core("nas").daemon({ type: "tasksChanged", data: [resolved] });
    opened.fake.core("nas").crash({ code: "unavailable", message: "host restarted" });
    // 断线时主机还在写最后一块，稍后才出现在列表里。
    await opened.app.clock!.runFor(1000);
    addTasks(opened.fake, "nas", urls(599).slice(500));
    await opened.until("1 个链接没有添加");
    expect(opened.says("添加途中断开了。")).toBe(true);
  });

  test("停止后只放回没有添加的，再打开时不再出现", async () => {
    const opened = await submit(urls(600), {
      before: (fake) => {
        importByHand()(fake);
        fake.core().respond("session.importCancel", () => {
          addTasks(fake, "local", [url(599)]);
          fake.core().updateImport(ID, finished(600, [598, 599], { cancelled: true }));
          return { ok: true };
        });
      },
    });
    await opened.until("正在添加 0 / 600");
    await opened.app.press("id:batch-stop");
    await opened.until("1 个链接没有添加");
    opened.app.onDialog(() => "放弃");
    await opened.app.press("id:batch-discard");
    await opened.app.waitFor("id:new-input");
    expect(input(opened)).toBe("");
    await close(opened);
    await openSheet(opened);
    expect(opened.app.shows("id:batch-status")).toBe(false);
  });
});

describe("找回", () => {
  test("重启后接着跟进还在进行的导入，没有添加的放回表单，不重复建", async () => {
    const first = await submit(urls(300), { before: importByHand() });
    await first.until("正在添加 0 / 300");
    await settle(first);
    const opened = await restart(first, (fake) => fake.core().updateImport(ID, running(256, 300)));
    await openSheetOnBatch(opened);
    await opened.until("正在添加 256 / 300");
    await close(opened);
    opened.fake.core().updateImport(ID, finished(300, [7]));
    await opened.until("有 1 个链接没有添加到「本机」");
    await opened.app.press("role:button[查看]");
    await opened.app.waitFor("id:batch-return");
    await opened.app.press("id:batch-return");
    expect(input(opened)).toBe(url(7));
    expect(opened.fake.argsOf("session.importStart")).toEqual([]);
    expect(opened.requests()).toEqual([]);
    expect(opened.fake.argsOf("session.importAck")).toEqual([{ importId: ID }]);
  });

  test("主机连不上时先说明，连上后核对下载列表，回到原来的主机", async () => {
    const first = await submit(urls(300), { before: importByHand("nas") }, "nas");
    await first.until("正在添加 0 / 300");
    await settle(first);
    let show = () => {};
    const visible = new Promise<void>((resolve) => {
      show = resolve;
    });
    const opened = await restart(first, (fake) => {
      addTasks(fake, "nas", urls(299));
      fake.fail("session.open:nas", new BridgeError("unavailable", "refused"), Number.POSITIVE_INFINITY);
      // 提示只显示 3 秒，等应用就绪也会耗掉这段时间：界面看得见了再让连接失败。
      const openSession = fake.handlers["session.open"]!;
      fake.handlers["session.open"] = async (args) => {
        if ((args as { hostId: string }).hostId === "nas") await visible;
        return openSession(args);
      };
    });
    show();
    await opened.until("还不能确定链接是否都已添加到「书房 NAS」");
    await opened.app.press("role:button[查看]");
    await opened.app.waitFor("role:button[重试]");
    opened.fake.heal("session.open:nas");
    await opened.app.press("role:button[重试]");
    await opened.until("1 个链接没有添加");
    await opened.app.press("role:button[放回输入框]");
    expect(input(opened)).toBe(url(299));
    expect(opened.app.texts("id:new-destination").join()).toContain("书房 NAS");
  });

  test("本机记录里没有 Cookie 与密码", async () => {
    const opened = await openNewTask({ before: (fake) => void fake.hold(METHOD.DAEMON_TASK_CREATE_MANY) });
    await openSheet(opened);
    await opened.app.paste("id:new-input", { text: `https://me:hunter2@files.example/a.bin\n${url(1)}` });
    await opened.app.press("id:new-options");
    await opened.app.type("id:new-cookies", "sid=secret");
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await opened.until("正在添加 0 / 2");
    const saved = JSON.stringify(opened.fake.argsOf("prefs.set"));
    expect(saved).toContain("https://files.example/a.bin");
    expect(saved).not.toContain("hunter2");
    expect(saved).not.toContain("secret");
  });
});

/** 有没处理完的批次时，打开的面板先显示它。 */
async function openSheetOnBatch({ app }: Opened): Promise<void> {
  await app.press("role:button[新建下载]");
  await app.waitFor("id:batch-status");
}
