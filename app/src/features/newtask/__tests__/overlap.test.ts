// 主机或设备很久才有结果：面板先关掉、又打开、又填了别的，或应用已经重启。
import { describe, expect, test } from "nsh/test";
import { BridgeError, type CaptureRequest, type FakeHost, type PrefValue, sampleCapture } from "../../../bridge";
import { type DaemonCreateTasksParams, type LinkDispatchParams, METHOD } from "../../../shared/protocol";
import { LINK, type Opened, type OpenOptions, openNewTask, openSheet, openWith, settle, sheetGone } from "./harness";

const A = "https://a.example/one.zip";
const B = "https://b.example/two.zip";
const C = "https://c.example/three.zip";
const D = "https://d.example/four.zip";
const OTHER = "https://files.example/other.zip";
const LIVING_ROOM = "7f3a91c2";

const input = ({ app }: Opened): string | null => app.value("id:new-input");
const canStart = ({ app }: Opened): boolean => app.enabled("id:new-start-button");

async function close(opened: Opened): Promise<void> {
  await opened.app.press("role:button[关闭] >> nth=0");
  await sheetGone(opened);
}

async function reopen(opened: Opened): Promise<void> {
  await close(opened);
  await openSheet(opened);
  await settle(opened);
}

async function replaceInput(opened: Opened, text: string): Promise<void> {
  await opened.app.clear("id:new-input");
  await opened.app.type("id:new-input", text);
  await settle(opened);
}

/** 建任务的请求已经发出，还没有答复。 */
const asked = ({ app, fake }: Opened) => app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_CREATE_MANY).length > 0);

const sendCapture = ({ app }: Opened, request: Partial<CaptureRequest>) =>
  app.host.send("capture", sampleCapture({ id: "c1", links: [{ url: LINK, fileName: null, size: null }], ...request }));

const results = ({ fake }: Opened) => fake.argsOf<{ id: string; result: string }>("capture.done");

async function toDevice(text: string): Promise<Opened> {
  const opened = await openWith(text, {
    before: (fake) => fake.core().respond(METHOD.AGENT_LINK_DISPATCH, () => ({ taskId: "there" })),
  });
  const { app } = opened;
  await app.press("id:new-destination");
  await app.waitFor("id:destination-sheet");
  await app.press(`id:destination-link:${LIVING_ROOM}`);
  await app.press("id:destination-sheet >> role:button[关闭]");
  await app.waitFor("id:destination-sheet", { state: "gone" });
  await settle(opened);
  return opened;
}

const dispatched = ({ fake }: Opened) => fake.argsOf<LinkDispatchParams>(METHOD.AGENT_LINK_DISPATCH);

/** 应用重启：存下的偏好还在，内存里的都没有了。 */
function savedPrefs({ fake }: Opened): Record<string, PrefValue> {
  const prefs: Record<string, PrefValue> = {};
  for (const { values } of fake.argsOf<{ values: Record<string, PrefValue | null> }>("prefs.set")) {
    for (const [key, value] of Object.entries(values)) {
      if (value === null) delete prefs[key];
      else prefs[key] = value;
    }
  }
  return prefs;
}

describe("关掉的面板不影响后来打开的", () => {
  test("批次还在连主机时关掉，重开后填别的：建好后面板不关，内容和草稿都在", async () => {
    const opened = await openWith(`${A}\n${B}`);
    const connect = opened.fake.hold("session.open");
    const answer = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    await replaceInput(opened, OTHER);
    connect();
    await asked(opened);
    await settle(opened);
    // 旧批次还在进行：新面板仍是表单，不换成它的进度。
    expect(input(opened)).toBe(OTHER);
    answer();
    await opened.app.waitUntil(() => opened.made() === 2);
    await settle(opened);
    expect(input(opened)).toBe(OTHER);
    await reopen(opened);
    expect(input(opened)).toBe(OTHER);
  });

  test("同样的时机来了外部唤起：它的面板留着，没有回报放弃", async () => {
    const opened = await openWith(`${A}\n${B}`);
    const connect = opened.fake.hold("session.open");
    const answer = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await close(opened);
    await sendCapture(opened, {});
    await opened.app.waitFor("id:new-input");
    connect();
    await asked(opened);
    await settle(opened);
    expect(input(opened)).toBe(LINK);
    answer();
    await opened.app.waitUntil(() => opened.made() === 2);
    await settle(opened);
    expect(input(opened)).toBe(LINK);
    expect(results(opened)).toEqual([]);
  });

  test("一个链接关掉后才建好：新填的草稿不会被清掉", async () => {
    const opened = await openWith(LINK);
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    await replaceInput(opened, OTHER);
    release();
    await opened.app.waitUntil(() => opened.made() === 1);
    await settle(opened);
    await reopen(opened);
    expect(input(opened)).toBe(OTHER);
  });

  test("新面板也已经关掉时，旧的成功了：新草稿还在", async () => {
    const opened = await openWith(LINK);
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    await replaceInput(opened, OTHER);
    await close(opened);
    release();
    await opened.app.waitUntil(() => opened.made() === 1);
    await settle(opened);
    await openSheet(opened);
    expect(input(opened)).toBe(OTHER);
  });

  test("新面板也已经关掉时，设备没有回音：新草稿还在", async () => {
    const opened = await toDevice(LINK);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("timeout", "no receipt"));
    const release = opened.fake.hold(METHOD.AGENT_LINK_DISPATCH);
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    await replaceInput(opened, OTHER);
    await close(opened);
    release();
    await opened.until("可能已经送到：ubuntu.iso");
    await openSheet(opened);
    expect(input(opened)).toBe(OTHER);
  });

  test("设备没有回音：旧内容不会盖掉新草稿", async () => {
    const opened = await toDevice(LINK);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("timeout", "no receipt"));
    const release = opened.fake.hold(METHOD.AGENT_LINK_DISPATCH);
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    await replaceInput(opened, OTHER);
    release();
    await settle(opened);
    expect(input(opened)).toBe(OTHER);
    await close(opened);
    // 面板打开期间提示先不显示，关掉之后再说。
    await opened.until("可能已经送到：ubuntu.iso");
    await openSheet(opened);
    expect(input(opened)).toBe(OTHER);
  });
});

describe("有结果之前重开，不能再提交一次", () => {
  test("两个链接：写明正在添加并停用按钮，只建两个", async () => {
    const opened = await openWith(`${A}\n${B}`);
    const release = opened.fake.hold("session.open");
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    expect(opened.says("有结果后才能再次提交")).toBe(true);
    expect(canStart(opened)).toBe(false);
    release();
    await opened.app.waitUntil(() => opened.made() === 2);
    await settle(opened);
    expect(opened.made()).toBe(2);
  });

  test("发给设备：设备只收到一份", async () => {
    const opened = await toDevice(LINK);
    const release = opened.fake.hold(METHOD.AGENT_LINK_DISPATCH);
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    expect(opened.says("有结果后才能再次发送")).toBe(true);
    expect(canStart(opened)).toBe(false);
    release();
    await settle(opened);
    expect(dispatched(opened)).toHaveLength(1);
  });

  test("连接失败后按钮恢复", async () => {
    const opened = await openWith(`${A}\n${B}`);
    opened.fake.fail("session.open", new BridgeError("unavailable", "offline"));
    const release = opened.fake.hold("session.open");
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    expect(canStart(opened)).toBe(false);
    release();
    await opened.app.waitUntil(() => canStart(opened));
    await opened.app.press("id:new-start-button");
    await opened.app.waitUntil(() => opened.made() === 2);
  });

  test("一直连不上：到时限后按钮恢复", async () => {
    const opened = await openWith(`${A}\n${B}`);
    opened.fake.hold("session.open");
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    expect(canStart(opened)).toBe(false);
    await opened.app.clock!.runFor(31_000);
    await opened.app.waitUntil(() => canStart(opened));
  });
});

test("分享的文字里没用上的部分：与粘贴一样写明", async () => {
  const opened = await openNewTask();
  await sendCapture(opened, {
    source: "share",
    text: "https://files.example/My Holiday Video.mp4",
    links: [{ url: "https://files.example/My", fileName: null, size: null }],
  });
  await opened.app.waitFor("id:new-input");
  await settle(opened);
  expect(opened.says("这些文字没有当作链接")).toBe(true);
  expect(opened.says("Holiday Video.mp4")).toBe(true);
});

describe("主机一直不答复时的外部唤起", () => {
  async function stuck(params: OpenOptions["params"]): Promise<{ opened: Opened; release: () => void }> {
    const opened = await openNewTask({ params });
    await sendCapture(opened, { cookies: "sid=secret" });
    await opened.app.waitFor("id:new-input");
    await settle(opened);
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    return { opened, release };
  }

  test("确认窗过一段时间可以关，回报可能已经送到；重启后再提交用同一个编号", async () => {
    const { opened, release } = await stuck({ surface: "capture" });
    await opened.until("有结果后才能关闭");
    expect(opened.app.shows("role:button[关闭]")).toBe(false);
    await opened.app.clock!.runFor(16_000);
    await opened.app.waitFor("role:button[关闭]");
    await close(opened);
    expect(results(opened)).toEqual([{ id: "c1", result: "uncertain" }]);
    const prefs = savedPrefs(opened);
    release();
    await opened.app.waitUntil(() => opened.requests().length === 1);
    const [first] = opened.requests();

    expect(JSON.stringify(prefs)).not.toContain("secret");
    const again = await openNewTask({ params: { prefs } });
    await openSheet(again);
    await again.app.paste("id:new-input", { text: LINK });
    await settle(again);
    expect(again.says("这次会先问清结果")).toBe(true);
    await again.app.press("id:new-start-button");
    await again.app.waitUntil(() => again.requests().length > 0);
    expect(again.requests()[0]!.batchId).toBe(first!.batchId);
  });

  test("应用内的面板回报失败，由界面自己提示不确定", async () => {
    const { opened } = await stuck({});
    await close(opened);
    expect(results(opened)).toEqual([{ id: "c1", result: "failed" }]);
    await opened.app.clock!.runFor(62_000);
    await opened.until("不确定是否已经添加");
  });
});

describe("上次的请求没有得到答复", () => {
  /** 第一次提交的两次询问都没有到主机。 */
  const unreached = (fake: FakeHost) => fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("timeout", "no answer"), 2);

  test("其实没到主机：按这次的参数建，不说上次已经添加", async () => {
    const opened = await openWith(LINK, { before: unreached });
    await opened.app.press("id:new-start-button");
    await opened.until("不确定是否已经添加");
    await opened.app.press("id:new-later");
    await sheetGone(opened);
    await settle(opened);
    expect(opened.requests().map(({ common }) => common.startPaused)).toEqual([true]);
    expect(opened.says("上次其实已经添加")).toBe(false);
  });

  test("再问时主机明确拒绝：写原因，不写没有回应", async () => {
    const opened = await openWith(LINK, { before: unreached });
    await opened.app.press("id:new-start-button");
    await opened.until("不确定是否已经添加");
    opened.fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("conflict", "busy"));
    await opened.app.press("id:new-start-button");
    await opened.app.waitUntil(() => canStart(opened) && opened.app.shows("id:new-reason"));
    expect(opened.app.texts("id:new-reason").join()).not.toContain("没有回应");
  });
});

/** 每条链接的 Cookie 不同，所以逐条提交；`refused` 里的被主机拒绝。 */
async function fourSites(received: DaemonCreateTasksParams[], error: { code: string }): Promise<Opened> {
  const opened = await openNewTask({
    before: (fake) =>
      fake.core().respond(METHOD.DAEMON_TASK_CREATE_MANY, (raw) => {
        const params = raw as DaemonCreateTasksParams;
        received.push(params);
        return {
          results: params.items.map(({ url }) => (url === B ? { error: { ...error, retryable: false } } : { taskId: `t-${url}` })),
        };
      }),
  });
  await openSheet(opened);
  for (const [index, url] of [A, B, C, D].entries()) {
    await opened.app.paste("id:new-input", { text: `\ncurl '${url}' -b 'sid=${index}'` });
    await settle(opened);
  }
  return opened;
}

const urlsOf = (received: readonly DaemonCreateTasksParams[]) => received.flatMap(({ items }) => items.map(({ url }) => url));

test("一条被拒绝：其余照常提交，只留下它并写明是哪一条", async () => {
  const received: DaemonCreateTasksParams[] = [];
  const opened = await fourSites(received, { code: "invalidArgument" });
  await opened.app.press("id:new-start-button");
  await opened.app.waitFor("id:new-reason");
  await settle(opened);
  expect(urlsOf(received).sort()).toEqual([A, B, C, D]);
  expect(input(opened)?.trim()).toBe(B);
  expect(opened.app.texts("id:new-reason").join()).toContain("two.zip");
});

test("密钥失效等整台主机的问题：不再试后面的，写明哪些没有发出", async () => {
  const received: DaemonCreateTasksParams[] = [];
  const opened = await fourSites(received, { code: "unauthorized" });
  await opened.app.press("id:new-start-button");
  await opened.app.waitFor("id:new-reason");
  expect(urlsOf(received)).toEqual([A, B]);
  expect(opened.says("没有发出：three.zip")).toBe(true);
});

describe("面板关掉之后的结果", () => {
  test("设备没有回音：同一条不会又写成没有发出", async () => {
    const opened = await toDevice(A);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("timeout", "no receipt"));
    const release = opened.fake.hold(METHOD.AGENT_LINK_DISPATCH);
    await opened.app.press("id:new-start-button");
    await close(opened);
    release();
    await opened.until("可能已经送到：one.zip");
    expect(opened.says("没有发出：one.zip")).toBe(false);
  });

  test("逐条提交途中关掉：点「查看」只剩被拒绝的那一条", async () => {
    const received: DaemonCreateTasksParams[] = [];
    const opened = await fourSites(received, { code: "invalidArgument" });
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await close(opened);
    release();
    await opened.until("two.zip");
    await opened.app.press("role:button[查看]");
    await opened.app.waitFor("id:new-input");
    await settle(opened);
    expect(urlsOf(received).sort()).toEqual([A, B, C, D]);
    expect(input(opened)).toBe(B);
    await opened.app.press("id:new-start-button");
    await opened.app.waitUntil(() => received.length === 5);
    expect(received.at(-1)!.common.cookies).toBe("sid=1");
  });
});
