import { describe, expect, test } from "nsh/test";
import { BridgeError, type CaptureRequest, type FakeHost, sampleCapture, type TorrentSubmission } from "../../../bridge";
import { type LinkDispatchParams, METHOD } from "../../../shared/protocol";
import { folderSheetAt } from "../../../shell/__tests__/harness";
import { LINK, type Opened, type OpenOptions, openNewTask, openSheet, openWith, settle, sheetGone } from "./harness";

const OTHER = "https://files.example/other.zip";
const MAGNET = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";
/** 样例主机里已经完成的任务。 */
const KNOWN = "https://images.example.com/2026/aurora-over-tromso.jpg";
const LIVING_ROOM = "7f3a91c2";
const BEDROOM = "c0ffee01";

/** 建任务请求依次遇到的情况：主机建好了但答复丢失；根本没有发出去。用完之后恢复正常。 */
type Mishap = "lost" | "notSent";

/** 直接替换处理函数时，失败要写成外壳给出的形状。 */
const shellFailure = (code: string, data: object | null = null): Error =>
  Object.assign(new Error(JSON.stringify({ code, message: "test", data })), { code: "ERR_NSH_HOST_ERROR" });

const mishaps = (left: Mishap[]) => (fake: FakeHost) => {
  const invoke = fake.handlers["core.invoke"]!;
  fake.handlers["core.invoke"] = async (params) => {
    const { method } = params as { method: string };
    const mishap = method === METHOD.DAEMON_TASK_CREATE_MANY ? left.shift() : undefined;
    if (mishap === "notSent") throw shellFailure("unavailable", { dispatchNotDelivered: true });
    const answer = await invoke(params);
    if (mishap === "lost") throw shellFailure("timeout");
    return answer;
  };
};

/** 点一次「开始下载」，停在「不确定」。 */
async function startUnsure(left: Mishap[], text = LINK): Promise<Opened> {
  const opened = await openWith(text, { before: mishaps(left) });
  await opened.app.press("id:new-start-button");
  await opened.until("不确定是否已经添加");
  return opened;
}

const startLabel = ({ app }: Opened): string => app.texts("id:new-start-button").join();
const batchIds = (opened: Opened): string[] => opened.requests().map(({ batchId }) => batchId);

describe("答复丢失", () => {
  test("第二次询问没有发出，不能说成没有添加；任务出现在列表里也不改成再下载一份", async () => {
    const opened = await startUnsure(["lost", "notSent"]);
    expect(opened.says("这次操作没有发出")).toBe(false);
    await settle(opened);
    expect(startLabel(opened)).toBe("开始下载");
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.made()).toBe(1);
    expect(new Set(batchIds(opened)).size).toBe(1);
    expect(opened.fake.argsOf(METHOD.DAEMON_TASK_CREATE)).toEqual([]);
  });

  test("再试时又没有发出：仍说不确定，之后还是同一个编号", async () => {
    const opened = await startUnsure(["lost", "lost", "notSent"]);
    await opened.app.press("id:new-start-button");
    await opened.until("不确定是否已经添加");
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.made()).toBe(1);
    expect(new Set(batchIds(opened)).size).toBe(1);
  });

  test("改点「稍后」：不建第二份，写明改动没有应用，能直接看那个任务", async () => {
    const opened = await startUnsure(["lost", "lost"]);
    await opened.app.press("id:new-later");
    await sheetGone(opened);
    await opened.until("上次其实已经添加，这次的改动没有应用");
    expect(opened.made()).toBe(1);
    expect(new Set(batchIds(opened)).size).toBe(1);
    await opened.app.press("role:button[查看]");
    await opened.until("任务 new-1");
  });

  test("改名之后再试：同样只有一份，并写明新名字没有应用", async () => {
    const opened = await startUnsure(["lost", "lost"], `${LINK}\n  out=first.iso`);
    await opened.app.clear("id:new-input");
    await opened.app.type("id:new-input", `${LINK}\n  out=second.iso`);
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    await opened.until("上次其实已经添加，这次的改动没有应用");
    expect(opened.made()).toBe(1);
    expect(new Set(batchIds(opened)).size).toBe(1);
  });

  test("上次建好的任务已被删掉：重新建一个", async () => {
    const opened = await startUnsure(["lost", "lost"]);
    opened.fake.core().daemon({ type: "tasksDeleted", data: { taskIds: ["new-1"] } });
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.made()).toBe(2);
    expect(new Set(batchIds(opened)).size).toBe(2);
    expect(opened.fake.core().task("new-2").url).toBe(LINK);
  });

  test("关掉面板再加同一个链接，也先问清", async () => {
    const opened = await startUnsure(["lost", "lost"]);
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    await openSheet(opened);
    await settle(opened);
    expect(opened.says("这次会先问清结果")).toBe(true);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.made()).toBe(1);
  });

  test("再加一个链接一起提交：没有答复的那个不会再建", async () => {
    const opened = await startUnsure(["lost", "lost"]);
    await opened.app.paste("id:new-input", { text: `\n${OTHER}` });
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.made()).toBe(2);
  });
});

test("等答复期间计划时间到了：建好后直接开始，不会一直暂停", async () => {
  const opened = await openWith(LINK);
  const { app, fake } = opened;
  await app.press("id:new-options");
  await app.press("id:new-start");
  await app.waitFor("id:task-schedule-sheet");
  await app.press("id:task-schedule-sheet >> text:1 小时后");
  await app.clock!.fastForward(3590 * 1000);
  const release = fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
  await app.press("id:new-start-button");
  await app.clock!.runFor(20 * 1000);
  release();
  await sheetGone(opened);
  expect(opened.requests()[0]!.common.startPaused).toBe(true);
  expect(fake.argsOf<{ taskId: string }>(METHOD.DAEMON_TASK_RESUME).map(({ taskId }) => taskId)).toEqual(["new-1"]);
});

describe("本机目录", () => {
  test("写不进去时不建任务，换一个目录后接着提交", async () => {
    let writable = false;
    const opened = await openWith(LINK, {
      before: (fake) => {
        fake.handlers["files.checkDirectory"] = () => Promise.resolve({ writable, needsAccess: false, removable: false, freeBytes: null });
        folderSheetAt("/storage/emulated/0/Movies")(fake);
      },
    });
    await opened.app.press("id:new-start-button");
    await opened.app.waitFor("id:new-remedy");
    expect(opened.requests()).toEqual([]);
    writable = true;
    await opened.app.press("role:button[换目录]");
    await opened.app.press("id:folder-choose");
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.requests()[0]!.common.saveDir).toBe("/storage/emulated/0/Movies");
  });
});

test("提交之后再改的选项不会混进这一次", async () => {
  const opened = await openWith(LINK);
  const { app, fake } = opened;
  await app.press("id:new-options");
  await app.type("id:new-referrer", "https://first.example/");
  const release = fake.hold("files.checkDirectory");
  await app.press("id:new-start-button");
  await app.type("id:new-referrer", "https://second.example/");
  release();
  await sheetGone(opened);
  expect(opened.requests()[0]!.common.referrer).toBe("https://first.example/");
});

test("草稿里的主机已移除：面板里写明，关掉后不再出现", async () => {
  const opened = await openWith(LINK);
  const { app, fake } = opened;
  await app.press("id:new-destination");
  await app.waitFor("id:destination-sheet");
  await app.press("id:destination-nas");
  await app.waitFor("id:destination-sheet", { state: "gone" });
  await settle(opened);
  await app.press("role:button[关闭]");
  await sheetGone(opened);
  await fake.handlers["hosts.remove"]({ id: "nas" });
  await openSheet(opened);
  await opened.until("已移除");
  await app.press("role:button[关闭] >> nth=1");
  await settle(opened);
  expect(opened.says("已移除")).toBe(false);
  expect(app.value("id:new-input")).toBe(LINK);
});

describe("外部确认窗", () => {
  async function confirmWindow(request: Partial<CaptureRequest> = {}): Promise<Opened> {
    const opened = await openNewTask({ params: { surface: "capture" } });
    await opened.app.host.send("capture", sampleCapture({ id: "c1", links: [{ url: LINK, fileName: null, size: null }], ...request }));
    await opened.app.waitFor("id:new-input");
    await settle(opened);
    return opened;
  }

  test("有结果之前关不掉并写明在等谁；没有成功时内容和原因都在", async () => {
    const opened = await confirmWindow();
    opened.fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("conflict", "busy"));
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await opened.until("有结果后才能关闭");
    expect(opened.app.shows("role:button[关闭]")).toBe(false);
    release();
    await opened.app.waitFor("role:button[关闭]");
    expect(opened.app.shows("id:new-reason")).toBe(true);
    expect(opened.app.value("id:new-input")).toBe(LINK);
  });
});

describe("已有草稿时，带内容打开的面板", () => {
  async function withDraft(): Promise<Opened> {
    const opened = await openWith(OTHER);
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    await opened.app.press("role:button[带链接新建]");
    await opened.app.waitFor("id:new-input");
    return opened;
  }
  const given = "https://files.example/given.iso";

  test("改过之后关掉可以恢复，原来的草稿不变", async () => {
    const opened = await withDraft();
    await opened.app.paste("id:new-input", { text: `\n${LINK}` });
    await settle(opened);
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    await opened.app.press("role:button[恢复]");
    await opened.app.waitFor("id:new-input");
    expect(opened.app.value("id:new-input")).toBe(`${given}\n${LINK}`);
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    await openSheet(opened);
    expect(opened.app.value("id:new-input")).toBe(OTHER);
  });

  test("没有改过就不提示", async () => {
    const opened = await withDraft();
    await settle(opened);
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    expect(opened.app.shows("role:button[恢复]")).toBe(false);
  });
});

describe("发给设备", () => {
  async function toDevices(fingerprints: readonly string[]): Promise<Opened> {
    const opened = await openWith(LINK, {
      before: (fake) => {
        const core = fake.core();
        const [sample] = core.snapshot.linkedDevices;
        const added = { ...sample!, fingerprint: BEDROOM, name: "卧室电脑" };
        core.replace({ ...core.snapshot, linkedDevices: [...core.snapshot.linkedDevices, added] });
        core.respond(METHOD.AGENT_LINK_DISPATCH, () => ({ taskId: "there" }));
      },
    });
    const { app } = opened;
    await app.press("id:new-destination");
    await app.waitFor("id:destination-sheet");
    for (const fingerprint of fingerprints) await app.press(`id:destination-link:${fingerprint}`);
    await app.press("id:destination-sheet >> role:button[关闭]");
    await app.waitFor("id:destination-sheet", { state: "gone" });
    await settle(opened);
    return opened;
  }
  const reached = ({ fake }: Opened) => fake.argsOf<LinkDispatchParams>(METHOD.AGENT_LINK_DISPATCH).map(({ fingerprint }) => fingerprint);
  const reopen = async (opened: Opened) => {
    // 说明条上也有一个「关闭」，面板自己的在最前面。
    await opened.app.press("role:button[关闭] >> nth=0");
    await sheetGone(opened);
    await openSheet(opened);
    await settle(opened);
  };

  test("两台里一台失败，关掉面板再发：已经送到的那台不会收到第二份", async () => {
    const opened = await toDevices([LIVING_ROOM, BEDROOM]);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("unavailable", "offline", { dispatchNotDelivered: true }));
    await opened.app.press("id:new-start-button");
    await opened.app.waitFor("id:new-reason");
    const [failed] = reached(opened);
    await reopen(opened);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(reached(opened).slice(2)).toEqual([failed!]);
  });

  test("没有回音后关掉：再打开时仍说明是哪一条", async () => {
    const opened = await toDevices([LIVING_ROOM]);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("timeout", "no receipt"));
    await opened.app.press("id:new-start-button");
    await opened.until("1 个链接可能已经送到");
    await reopen(opened);
    expect(opened.says("1 个链接可能已经送到")).toBe(true);
    await opened.app.press("role:button[重新发送]");
    expect(opened.app.value("id:new-input")).toBe(LINK);
  });

  test("发送途中关掉面板：提示写明是哪一条，点「查看」回来处理", async () => {
    const opened = await toDevices([LIVING_ROOM]);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("timeout", "no receipt"));
    const release = opened.fake.hold(METHOD.AGENT_LINK_DISPATCH);
    await opened.app.press("id:new-start-button");
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    release();
    await opened.until("可能已经送到：ubuntu.iso");
    await opened.app.press("role:button[查看]");
    await opened.until("1 个链接可能已经送到");
  });
});

test("多个链接时计划时间和限速不生效，写在主按钮上方", async () => {
  const opened = await openWith(LINK);
  await opened.app.press("id:new-options");
  await opened.app.type("id:new-limit", "512");
  await opened.app.paste("id:new-input", { text: `\n${OTHER}` });
  await settle(opened);
  expect(opened.app.texts("id:new-ignored").join()).toContain("限速");
});

describe("种子与磁力", () => {
  const btOff: NonNullable<OpenOptions["before"]> = (fake) => {
    const core = fake.core();
    const { daemon } = core.snapshot;
    const values = { ...daemon.config.values, bt_enabled: "false" };
    core.replace({ ...core.snapshot, daemon: { ...daemon, config: { ...daemon.config, values } } });
  };

  test("主机关掉 BT：提交前写明，给出设置入口；和普通链接一起时不拦其余的", async () => {
    const opened = await openWith(MAGNET, { before: btOff });
    expect(opened.app.texts("id:new-reason").join()).toContain("关闭了 BT");
    expect(opened.app.shows("id:new-remedy")).toBe(true);
    expect(opened.app.enabled("id:new-start-button")).toBe(false);
    await opened.app.paste("id:new-input", { text: `\n${LINK}` });
    await settle(opened);
    expect(opened.app.texts("id:new-reason").join()).toContain("关闭了 BT");
    expect(opened.app.enabled("id:new-start-button")).toBe(true);
  });

  test("种子没有回音：说明要重新选择，选好后发的是新文件", async () => {
    let picked = 0;
    const tokens: string[] = [];
    const opened = await openNewTask({
      before: (fake) => {
        fake.handlers["files.pickTorrents"] = () => {
          picked += 1;
          return Promise.resolve({ files: [{ token: `t${picked}`, name: "debian.torrent", size: 4096 }] });
        };
        const submit = fake.handlers["files.submitTorrents"]!;
        fake.handlers["files.submitTorrents"] = (params) => {
          const submission = params as TorrentSubmission;
          tokens.push(...submission.tokens);
          if (!submission.tokens.includes("t1")) return submit(params);
          const failure = { name: "debian.torrent", code: "unavailable" as const, message: "reply lost", data: { reason: "rpcReplyLost" as const } };
          return Promise.resolve({ created: [], failed: [failure as never] });
        };
      },
    });
    await opened.app.press("role:button[挑文件新建]");
    await opened.until("debian.torrent");
    await opened.app.press("id:new-start-button");
    await opened.until("请重新选择文件");
    await opened.app.press("role:button[重新选择]");
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(tokens).toEqual(["t1", "t2"]);
  });
});

for (const [width, height, fontScale] of [
  [320, 568, 1.6],
  [320, 568, 2],
  [360, 640, 2],
] as const) {
  test(`${width} × ${height}，字号 ${fontScale}：键盘弹出又有说明时，输入框和主按钮都看得到`, async () => {
    const keyboard = 253;
    const opened = await openNewTask({ open: { width, height, fontScale, clock: {} } });
    await openSheet(opened);
    await opened.app.setKeyboardHeight(keyboard);
    await opened.app.paste("id:new-input", { text: KNOWN });
    await settle(opened);
    const input = opened.app.layout("id:new-input")!;
    const button = opened.app.layout("id:new-start-button")!;
    expect(input.clipped).toBe(false);
    expect(input.y + input.height).toBeLessThanOrEqual(button.y);
    expect(button.y + button.height).toBeLessThanOrEqual(height - keyboard);
    expect(opened.app.shows("id:new-later")).toBe(true);
  });
}
