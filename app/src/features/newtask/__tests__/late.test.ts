// 上一次提交的结果来得晚：重开的面板、草稿、没核对完的批次，以及再问一次才知道的结果。
import { describe, expect, test } from "nsh/test";
import { BridgeError, type FakeHost, type PrefValue, sampleCapture } from "../../../bridge";
import { sampleTask } from "../../../bridge/fake/samples";
import { type DaemonCreateTasksParams, type LinkDispatchParams, METHOD, TASK_STATUS } from "../../../shared/protocol";
import { LINK, type Opened, type OpenOptions, openNewTask, openSheet, openWith, settle, sheetGone } from "./harness";

const A = "https://a.example/one.zip";
const B = "https://b.example/two.zip";
const OTHER = "https://files.example/other.zip";
const LIVING_ROOM = "7f3a91c2";

const input = ({ app }: Opened): string => app.value("id:new-input")?.trim() ?? "";
const canStart = ({ app }: Opened): boolean => app.enabled("id:new-start-button");
const reason = ({ app }: Opened): string => app.texts("id:new-reason").join();

async function close(opened: Opened): Promise<void> {
  await opened.app.press("role:button[关闭] >> nth=0");
  await sheetGone(opened);
}

async function reopen(opened: Opened): Promise<void> {
  await close(opened);
  await openSheet(opened);
  await settle(opened);
}

async function pickHost({ app }: Opened, hostId: string): Promise<void> {
  await app.press("id:new-destination");
  await app.press(`id:destination-${hostId}`);
  await app.waitFor("id:destination-sheet", { state: "gone" });
  await app.waitUntil(() => app.enabled("id:new-start-button"));
}

async function toNas(text: string, options: OpenOptions = {}): Promise<Opened> {
  const opened = await openWith(text, options);
  await pickHost(opened, "nas");
  await settle(opened);
  return opened;
}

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
function restart({ fake }: Opened, before?: (fake: FakeHost) => void, options: OpenOptions = {}): Promise<Opened> {
  const prefs: Record<string, PrefValue> = {};
  for (const { values } of fake.argsOf<{ values: Record<string, PrefValue | null> }>("prefs.set")) {
    for (const [key, value] of Object.entries(values)) {
      if (value === null) delete prefs[key];
      else prefs[key] = value;
    }
  }
  return openNewTask({ ...options, params: { prefs }, before });
}

const refusing =
  (hostId: string, refused: readonly string[]) =>
  (fake: FakeHost): void =>
    fake.core(hostId).respond(METHOD.DAEMON_TASK_CREATE_MANY, (raw) => ({
      results: (raw as DaemonCreateTasksParams).items.map(({ url }) =>
        refused.includes(url) ? { error: { code: "invalidArgument", retryable: false } } : { taskId: `t-${url}` },
      ),
    }));

describe("重开的面板里还有上次提交的链接", () => {
  for (const [name, text, count] of [
    ["一条", A, 1],
    ["批量", `${A}\n${B}`, 2],
  ] as const) {
    test(`${name}发到别的主机，成功后：去掉并写明，用户新填的留着，草稿里也没有了`, async () => {
      const opened = await toNas(text);
      const release = opened.fake.hold("session.open");
      await opened.app.press("id:new-start-button");
      await reopen(opened);
      await opened.app.paste("id:new-input", { text: `\n${OTHER}` });
      await settle(opened);
      release();
      await opened.until("已添加到「书房 NAS」");
      await settle(opened);
      expect(opened.made("nas")).toBe(count);
      expect(input(opened)).toBe(OTHER);
      await reopen(opened);
      expect(input(opened)).toBe(OTHER);
    });
  }

  test("发给设备，成功后：去掉并写明，不会再发一份", async () => {
    const opened = await toDevice(LINK);
    const release = opened.fake.hold(METHOD.AGENT_LINK_DISPATCH);
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    release();
    await opened.until("已发送到「");
    expect(input(opened)).toBe("");
    expect(dispatched(opened)).toHaveLength(1);
  });

  test("设备没有回音：移到「可能已经送到」，不留在输入框", async () => {
    const opened = await toDevice(LINK);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("timeout", "no receipt"));
    const release = opened.fake.hold(METHOD.AGENT_LINK_DISPATCH);
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    release();
    await opened.until("1 个链接可能已经送到");
    expect(input(opened)).toBe("");
  });

  test("设备没有收：留下并写明原因", async () => {
    const opened = await toDevice(LINK);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("conflict", "busy"));
    const release = opened.fake.hold(METHOD.AGENT_LINK_DISPATCH);
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    release();
    await opened.app.waitUntil(() => canStart(opened) && reason(opened) !== "");
    expect(input(opened)).toBe(LINK);
  });

  test("主机拒绝了一条：留下并写明原因", async () => {
    const opened = await toNas(A, { before: refusing("nas", [A]) });
    const release = opened.fake.hold("session.open");
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    release();
    await opened.app.waitUntil(() => canStart(opened) && reason(opened) !== "");
    expect(input(opened)).toBe(A);
  });

  test("批量里有一条失败：只留它；单独成功之后，批次不再要求放回", async () => {
    const opened = await toNas(`${A}\n${B}`, { before: refusing("nas", [B]) });
    const release = opened.fake.hold("session.open");
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    release();
    await opened.app.waitUntil(() => input(opened) === B && canStart(opened));
    expect(reason(opened)).not.toBe("");
    refusing("nas", [])(opened.fake);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    await openSheet(opened);
    expect(input(opened)).toBe("");
    expect(opened.says("没有添加")).toBe(false);
  });

  test("结果出来时面板也关着，应用随后重启：草稿里不再有它", async () => {
    const opened = await toNas(`${A}\n${B}`);
    const release = opened.fake.hold("session.open");
    await opened.app.press("id:new-start-button");
    await reopen(opened);
    await opened.app.paste("id:new-input", { text: `\n${OTHER}` });
    await settle(opened);
    await close(opened);
    release();
    await opened.app.waitUntil(() => opened.made("nas") === 2);
    await settle(opened);
    const again = await restart(opened);
    await openSheet(again);
    await settle(again);
    expect(input(again)).toBe(OTHER);
    expect(again.says("已添加到「书房 NAS」")).toBe(true);
  });
});

describe("批次还没有核对完", () => {
  /** 往 NAS 批量添加时断开，重启后 NAS 连不上。 */
  async function unchecked(): Promise<{ opened: Opened; connect: () => void }> {
    const first = await toNas(`${A}\n${B}`);
    first.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await first.app.press("id:new-start-button");
    await first.until("正在添加 0 / 2");
    await settle(first);
    let connect = () => {};
    const opened = await restart(first, (fake) => {
      const reachable = new Promise<void>((resolve) => {
        connect = resolve;
      });
      const openSession = fake.handlers["session.open"]!;
      fake.handlers["session.open"] = async (args) => {
        if ((args as { hostId: string }).hostId === "nas") await reachable;
        return openSession(args);
      };
      fake.core("nas").daemon({ type: "tasksChanged", data: [sampleTask({ taskId: "there", url: A })] });
    });
    await openSheet(opened);
    return { opened, connect: () => connect() };
  }

  test("马上能填别的并下载到本机，核对写在横幅里", async () => {
    const { opened } = await unchecked();
    expect(opened.says("正在核对哪些链接已经添加到「书房 NAS」")).toBe(true);
    await opened.app.paste("id:new-input", { text: A });
    await settle(opened);
    expect(canStart(opened)).toBe(true);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.made()).toBe(1);
  });

  test("核对完：已经添加的从表单去掉，没有添加的能放回", async () => {
    const { opened, connect } = await unchecked();
    await opened.app.paste("id:new-input", { text: `${A}\n${OTHER}` });
    await opened.app.press("id:new-destination");
    await opened.app.press("id:destination-nas");
    await opened.app.waitFor("id:destination-sheet", { state: "gone" });
    connect();
    await opened.until("1 个链接没有添加");
    await settle(opened);
    expect(input(opened)).toBe(OTHER);
    expect(canStart(opened)).toBe(true);
    expect(opened.app.shows("role:button[放回输入框]")).toBe(true);
  });

  test("主机的任务行太宽、装不下整页：减小每页行数核对完，后面几页里的链接也排除", async () => {
    const { opened, connect } = await unchecked();
    const tasks = [sampleTask({ taskId: "before", url: OTHER }), sampleTask({ taskId: "there", url: A })];
    opened.fake.core("nas").respond(METHOD.DAEMON_TASK_LIST, (raw) => {
      const { cursor = "", limit } = raw as { cursor?: string; limit: number };
      if (limit > 1) throw new BridgeError("invalidArgument", "these tasks do not fit in one reply");
      return tasks.filter(({ taskId }) => taskId > cursor).slice(0, limit);
    });
    connect();
    await opened.until("1 个链接没有添加");
    await opened.app.press("role:button[放回输入框]");
    await settle(opened);
    expect(input(opened)).toBe(B);
    const pages = opened.fake.argsOf<{ cursor?: string; limit: number }>(METHOD.DAEMON_TASK_LIST);
    expect(pages.filter(({ limit }) => limit === 1).map(({ cursor }) => cursor ?? "")).toEqual(["", "before", "there"]);
    expect(pages.filter(({ limit }) => limit === 2000)).toHaveLength(1);
  });

  test("核对完之前：同一批的链接在那台主机上拦住并写明，别的链接不受影响", async () => {
    const first = await toNas(`${A}\n${B}`);
    const release = first.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await first.app.press("id:new-start-button");
    await first.until("正在添加 0 / 2");
    await settle(first);
    const opened = await restart(first, (fake) => void fake.hold(METHOD.DAEMON_TASK_LIST));
    release();
    await openSheet(opened);
    await opened.app.paste("id:new-input", { text: A });
    await opened.app.press("id:new-destination");
    await opened.app.press("id:destination-nas");
    await opened.app.waitFor("id:destination-sheet", { state: "gone" });
    await opened.until("可能已经添加到「书房 NAS」，核对完才能再次添加");
    expect(canStart(opened)).toBe(false);
    await opened.app.clear("id:new-input");
    await opened.app.paste("id:new-input", { text: OTHER });
    await settle(opened);
    expect(canStart(opened)).toBe(true);
  });
});

describe("再问上次的结果", () => {
  /** 主机建好了，但两次询问的答复都丢了。 */
  const losingAnswers = (fake: FakeHost): void => {
    let left = 2;
    const invoke = fake.handlers["core.invoke"]!;
    fake.handlers["core.invoke"] = async (params) => {
      const answer = await invoke(params);
      if ((params as { method: string }).method !== METHOD.DAEMON_TASK_CREATE_MANY || left === 0) return answer;
      left -= 1;
      throw Object.assign(new Error(JSON.stringify({ code: "timeout", message: "test", data: null })), { code: "ERR_NSH_HOST_ERROR" });
    };
  };

  async function unsure(text: string, options: OpenOptions = {}): Promise<Opened> {
    const opened = await openWith(text, { ...options, before: losingAnswers });
    await opened.app.press("id:new-start-button");
    await opened.until("不确定是否已经添加");
    return opened;
  }

  test("已经下载完：写明上次已添加，不说已开始；可以再下载一份", async () => {
    const opened = await unsure(LINK, { status: TASK_STATUS.completed });
    opened.fake.core().respond(METHOD.DAEMON_TASK_CREATE, () => ({ taskId: "copy" }));
    await opened.app.press("id:new-start-button");
    await opened.until("上次已经添加，并且已经下载完成");
    expect(opened.says("已开始下载")).toBe(false);
    expect(opened.fake.argsOf(METHOD.DAEMON_TASK_CREATE)).toEqual([]);
    await opened.app.press("id:new-remedy");
    await sheetGone(opened);
    expect(opened.fake.argsOf(METHOD.DAEMON_TASK_CREATE)).toHaveLength(1);
  });

  const withPassword = (password: string) => `https://bob:${password}@files.example/a.zip`;

  test("改了网址里的密码，主机已按旧的建好：写明改动没有应用", async () => {
    const opened = await unsure(withPassword("old"));
    await opened.app.clear("id:new-input");
    await opened.app.type("id:new-input", withPassword("new"));
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    await opened.until("这次的改动没有应用");
    expect(opened.made()).toBe(1);
  });

  test("重启后密码无从比较：写不确定，本机也没有存密码", async () => {
    const first = await unsure(withPassword("old"));
    await settle(first);
    expect(JSON.stringify(first.fake.argsOf("prefs.set"))).not.toContain("old");
    const opened = await restart(first);
    // 主机上的那个是按旧密码建的。
    const task = sampleTask({ taskId: "new-1", url: withPassword("old"), status: TASK_STATUS.downloading });
    opened.fake.core().daemon({ type: "taskChanged", data: task });
    opened.fake.core().respond(METHOD.DAEMON_TASK_CREATE_MANY, () => ({ results: [{ taskId: "new-1" }] }));
    await openSheet(opened);
    await opened.app.clear("id:new-input");
    await opened.app.paste("id:new-input", { text: withPassword("new") });
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    await opened.until("不确定是否用上了这次的改动");
  });
});

test("外部确认窗还没有连上主机：写明关掉就不会下载，关掉后也确实没有发出", async () => {
  const opened = await openNewTask({ params: { surface: "capture" } });
  await opened.app.host.send("capture", sampleCapture({ id: "c1", links: [{ url: LINK, fileName: null, size: null }] }));
  await opened.app.waitFor("id:new-input");
  // 发往当前主机时用已有的会话，不会再连一次。
  await pickHost(opened, "nas");
  await settle(opened);
  const release = opened.fake.hold("session.open");
  await opened.app.press("id:new-start-button");
  await opened.app.clock!.runFor(16_000);
  await opened.until("现在关掉，就不会下载");
  await close(opened);
  expect(opened.fake.argsOf<{ result: string }>("capture.done").map(({ result }) => result)).toEqual(["failed"]);
  release();
  await settle(opened);
  expect(opened.requests("nas")).toEqual([]);
});

test("改过编号范围后没有连上，点「查看」再发：每一条都还走命令里的代理", async () => {
  const opened = await openWith("curl -x http://proxy.example:8080 'https://a.example/f[1-3].zip'");
  await opened.app.clear("id:new-input");
  await opened.app.type("id:new-input", "https://a.example/f[4-6].zip");
  await settle(opened);
  opened.fake.fail("session.open", new BridgeError("unavailable", "offline"));
  const release = opened.fake.hold("session.open");
  await opened.app.press("id:new-start-button");
  await close(opened);
  release();
  await opened.app.waitFor("role:button[查看]");
  await opened.app.press("role:button[查看]");
  await opened.app.waitFor("id:new-input");
  await settle(opened);
  await opened.app.press("id:new-start-button");
  await opened.app.waitUntil(() => opened.made() === 3);
  expect(opened.requests().map(({ common }) => common.proxyUrl)).toEqual(["http://proxy.example:8080"]);
});

describe("Android 分享的文字，外壳只取得出一部分", () => {
  const THUNDER = `thunder://${btoa(`AA${B}ZZ`)}`;

  async function share(text: string, urls: readonly string[]): Promise<Opened> {
    const opened = await openNewTask();
    const links = urls.map((url) => ({ url, fileName: null, size: null }));
    await opened.app.host.send("capture", sampleCapture({ id: "c1", source: "share", text, links }));
    await opened.app.waitFor("id:new-input");
    await settle(opened);
    return opened;
  }

  const sent = async (opened: Opened): Promise<DaemonCreateTasksParams[]> => {
    await opened.app.press("id:new-start-button");
    await opened.app.waitUntil(() => opened.requests().length > 0);
    return [...opened.requests()];
  };

  test("参数里有空格：整条网址都在", async () => {
    const opened = await share("https://a.example/get?name=My Movie.mkv&token=abc", ["https://a.example/get?name=My"]);
    const [request] = await sent(opened);
    expect(request!.items.map(({ url }) => decodeURI(url))).toEqual(["https://a.example/get?name=My Movie.mkv&token=abc"]);
  });

  test("迅雷链接加普通链接：两条都下载", async () => {
    const opened = await share(`${THUNDER}\n${A}`, [A]);
    const requests = await sent(opened);
    expect(requests.flatMap(({ items }) => items.map(({ url }) => url)).sort()).toEqual([A, B]);
  });

  test("整段 cURL：Cookie 与代理都带上", async () => {
    const opened = await share(`curl '${A}' -b 'sid=1' -x http://proxy.example:8080`, [A]);
    const [request] = await sent(opened);
    expect(request!.common.cookies).toBe("sid=1");
    expect(request!.common.proxyUrl).toBe("http://proxy.example:8080");
  });

  test("不支持的链接加普通链接：写明哪条不支持", async () => {
    const opened = await share(`sftp://a.example/x.zip\n${A}`, [A]);
    await opened.until("不支持 sftp 链接");
    expect(canStart(opened)).toBe(true);
  });
});
