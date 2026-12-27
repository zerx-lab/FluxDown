import { describe, expect, test } from "nsh/test";
import { BridgeError, type CaptureRequest, type FakeHost, SAMPLE_HOSTS, sampleCapture } from "../../../bridge";
import { type LinkDispatchParams, METHOD } from "../../../shared/protocol";
import { folderSheetAt } from "../../../shell/__tests__/harness";
import { overflowing } from "../../task/__tests__/harness";
import { APP_DIR, LINK, type Opened, type OpenOptions, openNewTask, openSheet, openWith, settle, sheetGone } from "./harness";

const DEFAULT_DIR = "/storage/emulated/0/Download";
const SHARED_DIR = `${DEFAULT_DIR}/FluxDown`;
const SOURCE_DIR = "/storage/emulated/0/Browser";
const SOURCE_NAME = "内部存储 › Browser";
const MOVIES = "/storage/emulated/0/Movies";
const LIVING_ROOM = "link:7f3a91c2";

async function capture(request: Partial<CaptureRequest>, options: OpenOptions = {}): Promise<Opened> {
  const opened = await openNewTask(options);
  await opened.app.host.send("capture", sampleCapture({ id: "c1", links: [{ url: LINK, fileName: null, size: null }], ...request }));
  await opened.app.waitFor("id:new-input");
  await settle(opened);
  return opened;
}

const start = ({ app }: Opened) => app.press("id:new-start-button");
const saveDirs = (opened: Opened) => opened.requests().map(({ common }) => common.saveDir);
/** 设备收下发去的链接。 */
const receives = (fake: FakeHost) => fake.core().respond(METHOD.AGENT_LINK_DISPATCH, () => ({ taskId: "there" }));
const dispatched = ({ fake }: Opened) => fake.argsOf<LinkDispatchParams>(METHOD.AGENT_LINK_DISPATCH);

async function sendTo({ app }: Opened, target: string): Promise<void> {
  await app.press("id:new-destination");
  await app.waitFor("id:destination-sheet");
  await app.press(`id:destination-${target}`);
  if (target.startsWith("link:")) await app.press("id:destination-sheet >> role:button[关闭]");
  await app.waitFor("id:destination-sheet", { state: "gone" });
}

/** 选目录的面板停在 `path`；能不能写由 `folder` 决定，中途可以改。 */
const picks = (path: string, folder = { writable: true }) => (fake: FakeHost) => {
  folderSheetAt(path)(fake);
  fake.handlers["files.checkDirectory"] = () =>
    Promise.resolve({ writable: folder.writable, needsAccess: false, removable: false, freeBytes: null });
};

/** 记下确认框里的话；`agree` 为 false 时取消。 */
function answer({ app }: Opened, reply: { agree: boolean }): string[] {
  const messages: string[] = [];
  app.onDialog((dialog) => {
    messages.push(dialog.message ?? "");
    return reply.agree ? (dialog.buttons.find((button) => button !== "取消") ?? null) : "取消";
  });
  return messages;
}

describe("外部唤起的说明", () => {
  test("只有原文：原样放进输入框并逐行说明，不提供直接下载", async () => {
    const text = "看看这个\nsftp://files.example/a.iso";
    const opened = await capture({ links: [], text });
    expect(opened.app.value("id:new-input")).toBe(text);
    expect(opened.says("不支持 sftp 链接")).toBe(true);
    expect(opened.app.shows("id:capture-silent")).toBe(false);
  });

  test("磁贴没有读到链接：面板里说明原因", async () => {
    const opened = await capture({ source: "tile", links: [], text: null });
    expect(opened.says("剪贴板里没有链接，请在这里粘贴或输入。")).toBe(true);
    const found = await capture({ source: "tile" });
    expect(found.says("剪贴板里没有链接")).toBe(false);
  });

  test("分享来的命令与粘贴一样整理：Cookie 进入请求，不留在输入框", async () => {
    const opened = await capture({ links: [], text: `curl '${LINK}' -H 'Cookie: sid=secret'` });
    expect(opened.app.value("id:new-input")).toBe(LINK);
    await start(opened);
    await sheetGone(opened);
    expect(opened.requests()[0]!.common.cookies).toBe("sid=secret");
  });

  test("写明来源、网站与登录状态，不显示 Cookie 和请求头的内容", async () => {
    const opened = await capture({
      source: "share",
      referer: "https://forum.example/t/1",
      cookies: "sid=secret",
      headers: { "X-Auth-Token": "hunter2" },
    });
    expect(opened.says("来自其他应用的分享 · forum.example · 带有登录状态")).toBe(true);
    expect(opened.says("secret") || opened.says("hunter2")).toBe(false);
  });

  test("展开选项时，带来的登录请求头是遮住的；看不到也照样提交，普通的请求头直接显示", async () => {
    const headers = { Authorization: "Basic aHVudGVyMg==" };
    const opened = await capture({ source: "browser", headers });
    const { app } = opened;
    await app.press("id:new-options");
    await app.waitFor("role:button[显示内容 请求头]");
    expect((JSON.stringify(app.accessibility()) + app.texts().join()).includes("aHVudGVyMg")).toBe(false);
    await app.press("role:button[显示内容 请求头]");
    expect(app.value("id:new-headers")).toBe("Authorization: Basic aHVudGVyMg==");
    await start(opened);
    await sheetGone(opened);
    expect(opened.requests()[0]?.common.headers).toEqual(headers);

    const plain = await capture({ headers: { "X-Site": "a" } });
    await plain.app.press("id:new-options");
    await plain.app.waitFor("id:new-headers");
    expect(plain.app.value("id:new-headers")).toBe("X-Site: a");
  });

  test("选项已经展开：自己写的登录请求头不会中途遮住，接着粘贴的命令带来的要遮住", async () => {
    const opened = await openWith(LINK);
    const { app } = opened;
    await app.press("id:new-options");
    await app.type("id:new-headers", "X-Token: mine");
    expect(app.value("id:new-headers")).toBe("X-Token: mine");

    // 有两个链接时各用各的请求头，面板只显示共用的，所以换成只有命令里的那一个。
    await app.clear("id:new-input");
    await app.paste("id:new-input", { text: "curl https://files.example/debian.iso -H 'Authorization: Basic aHVudGVyMg=='" });
    await settle(opened);
    await app.waitFor("role:button[显示内容 请求头]");
    expect((JSON.stringify(app.accessibility()) + app.texts().join()).includes("aHVudGVyMg")).toBe(false);
  });

  test("免打扰没有建成任务：写明原因，不显示原始错误", async () => {
    const opened = await capture({ failure: { code: "internal", message: "database is locked" } });
    expect(opened.says("没有自动开始下载")).toBe(true);
    expect(opened.says("database is locked")).toBe(false);
    expect(opened.says("操作失败，请重试。")).toBe(true);
    expect(opened.app.shows("role:button[详情]")).toBe(false);
  });

  test("网页里取不到的文件：直接写原因，可以用系统浏览器打开原网页", async () => {
    const page = "https://bank.example/statement";
    const message = "这个文件只存在于网页里。";
    const opened = await capture({ source: "browser", links: [], referer: page, failure: { code: "unsupported", message: "blob: url", text: message } });
    expect(opened.says(message)).toBe(true);
    await opened.app.press("role:button[用系统浏览器打开]");
    expect(opened.fake.argsOf("system.openUrl")).toEqual([{ url: page }]);
  });
});

describe("唤起带来的内容", () => {
  test("链接原样使用，不展开编号范围；文件名只作建议，视频流标记与请求信息照带", async () => {
    const url = "https://files.example/photo[1-20].jpg";
    const asked = { userAgent: "Browser/1", headers: { "X-Site": "a" } };
    const referer = "https://forum.example/t/1";
    const opened = await capture({ links: [{ url, fileName: "cover.jpg", size: null }], hlsHint: true, referer, ...asked });
    await start(opened);
    await sheetGone(opened);
    const [request] = opened.requests();
    expect(request?.items).toEqual([{ url, fileName: "cover.jpg", checksum: "", hlsHint: true, nameIsHint: true }]);
    const { userAgent, headers, referrer } = request!.common;
    expect({ userAgent, headers, referrer }).toEqual({ ...asked, referrer: referer });
  });

  test("提交表单换来的文件：带上表单内容单独建，不用 GET 去探测", async () => {
    const opened = await capture({ source: "browser", form: "id=42&type=csv" });
    await start(opened);
    await sheetGone(opened);
    expect(opened.fake.argsOf(METHOD.DAEMON_TASK_CREATE)).toMatchObject([
      { request: { url: LINK, method: "POST", body: { kind: "urlencoded", raw: "id=42&type=csv" } } },
    ]);
    // 主机的批量接口不收表单内容。
    expect(opened.fake.argsOf(METHOD.DAEMON_TASK_CREATE_MANY)).toEqual([]);
    expect(opened.fake.argsOf("daemon.link.probe")).toEqual([]);
  });

  test("种子文件：列在面板里，用外壳给的令牌提交", async () => {
    const opened = await capture({ links: [], torrentTokens: [{ token: "tk1", name: "ubuntu.torrent", size: 1024 }] });
    expect(opened.says("ubuntu.torrent")).toBe(true);
    await start(opened);
    await sheetGone(opened);
    expect(opened.fake.argsOf<{ tokens: string[] }>("files.submitTorrents").map(({ tokens }) => tokens)).toEqual([["tk1"]]);
  });
});

describe("按文件类型选设备（#1244）", () => {
  test("命中规则：预选那台设备；来源页与 UA 只作参考，不用再确认", async () => {
    const hints = { referer: "https://forum.example/t/1", userAgent: "Browser/1" };
    const opened = await capture({ suggestedTarget: LIVING_ROOM, ...hints }, { before: receives });
    const messages = answer(opened, { agree: false });
    await start(opened);
    await sheetGone(opened);
    expect(messages).toEqual([]);
    expect(dispatched(opened).map(({ url }) => url)).toEqual([LINK]);
    expect(opened.requests()).toEqual([]);
  });

  test("没有发送：请求带有发不过去的设置", async () => {
    const opened = await capture({ routingError: "captureRoutingContextRequired", cookies: "sid=1" });
    expect(opened.says("没有按文件类型规则发送")).toBe(true);
    expect(opened.says("该下载需要无法下发到其他设备的请求设置。")).toBe(true);
  });

  for (const [routingError, reason] of [
    ["captureRoutingTargetUnavailable", "所选设备已不可用"],
    ["captureRoutingDispatchFailed", "下载未能下发"],
  ] as const) {
    test(`没有发送：${reason}；预选那台设备，改投别处后不再提`, async () => {
      const opened = await capture({ routingError, suggestedTarget: LIVING_ROOM });
      expect(opened.says("没有发送到「客厅电脑」")).toBe(true);
      expect(opened.says(reason)).toBe(true);
      await sendTo(opened, "local");
      expect(opened.says(reason)).toBe(false);
    });
  }
});

describe("来源指定的目录", () => {
  test("不能写：先拦下，换成默认位置后可以下载", async () => {
    const opened = await capture({ saveDir: SOURCE_DIR, saveDirState: "unwritable" });
    await start(opened);
    await opened.until(`无法保存到${SOURCE_NAME}，请先换一个保存位置。`);
    expect(opened.requests()).toEqual([]);

    await opened.app.press("role:button[使用默认位置]");
    await opened.app.waitUntil(() => !opened.says(SOURCE_NAME));
    await start(opened);
    await sheetGone(opened);
    expect(saveDirs(opened)).toEqual([DEFAULT_DIR]);
  });

  test("不能写，但用户重新选中它并核对过：可以用", async () => {
    const opened = await capture({ saveDir: SOURCE_DIR, saveDirState: "unwritable" }, { before: picks(SOURCE_DIR) });
    await opened.app.press("role:button[选择文件夹]");
    await opened.app.press("id:place-download");
    await opened.app.press("id:folder-choose");
    await opened.app.waitUntil(() => !opened.says("请换一个保存位置"));
    await start(opened);
    await sheetGone(opened);
    expect(saveDirs(opened)).toEqual([SOURCE_DIR]);
  });

  test("待确认：写明是哪里，提交时先试写，写不进去就留在面板里", async () => {
    const folder = { writable: false };
    const opened = await capture({ saveDir: SOURCE_DIR, saveDirState: "confirm" }, { before: picks(SOURCE_DIR, folder) });
    expect(opened.says(`来源应用指定了${SOURCE_NAME}`)).toBe(true);
    await start(opened);
    await opened.until("无法保存到这个文件夹，请换一个。");
    expect(opened.requests()).toEqual([]);

    folder.writable = true;
    await start(opened);
    await sheetGone(opened);
    expect(saveDirs(opened)).toEqual([SOURCE_DIR]);
  });
});

describe("登录信息离开这部手机", () => {
  test("留在这部手机上：不问，照常带上 Cookie", async () => {
    const opened = await capture({ cookies: "sid=1" });
    const messages = answer(opened, { agree: false });
    await start(opened);
    await sheetGone(opened);
    expect(messages).toEqual([]);
    expect(opened.requests().map(({ common }) => common.cookies)).toEqual(["sid=1"]);
  });

  test("改投其他主机：先确认；取消什么也不发，同意后才连同 Cookie 发给它", async () => {
    const opened = await capture({ cookies: "sid=1" });
    await sendTo(opened, "nas");
    await settle(opened);
    const reply = { agree: false };
    const messages = answer(opened, reply);
    await start(opened);
    await opened.app.waitUntil(() => messages.length === 1);
    expect(messages[0]).toContain(`「${SAMPLE_HOSTS.find(({ id }) => id === "nas")?.name}」`);
    expect(opened.requests("nas")).toEqual([]);

    reply.agree = true;
    await start(opened);
    await sheetGone(opened);
    expect(opened.requests("nas").map(({ common }) => common.cookies)).toEqual(["sid=1"]);
    expect(opened.requests()).toEqual([]);
  });

  test("发到设备：先写明它收不到什么，同意后只发链接", async () => {
    const opened = await capture({ cookies: "sid=1" }, { before: receives });
    await sendTo(opened, LIVING_ROOM);
    const messages = answer(opened, { agree: true });
    await start(opened);
    await sheetGone(opened);
    expect(messages).toHaveLength(1);
    expect(messages[0]).toContain("客厅电脑不会收到：Cookie");
    const [sent] = dispatched(opened);
    expect(sent?.url).toBe(LINK);
    expect(JSON.stringify(sent)).not.toContain("sid=1");
  });
});

describe("以后直接下载", () => {
  const SILENT = "download.silent_download";
  const silent = ({ fake }: Opened) => fake.core().snapshot.preferences.values[SILENT];

  test("在外部确认窗里就能打开，并写明去哪里关（#1331）", async () => {
    const opened = await capture({}, { params: { surface: "capture" } });
    await opened.app.press("id:capture-silent");
    await opened.until("要关闭，请到「设置」>「下载任务」>「直接开始，不弹窗」");
    expect(silent(opened)).toBe(true);
  });

  test("连着别的主机时写明登录状态会直接发过去，在这部手机上不写", async () => {
    const describe = ({ app }: Opened) => app.accessibility("id:capture-silent")?.description;
    const remote = await capture({}, { before: (fake) => void fake.handlers["hosts.setCurrent"]({ id: "nas" }) });
    expect(describe(remote)).toContain("登录状态也会直接发到「书房 NAS」");
    expect(describe(await capture({}))).not.toContain("登录状态");
  });

  test("已经打开、这次因故退回确认时不再出现", async () => {
    const opened = await capture({}, {
      before: (fake) => {
        const core = fake.core();
        const { preferences } = core.snapshot;
        core.replace({ ...core.snapshot, preferences: { ...preferences, values: { ...preferences.values, [SILENT]: true } } });
      },
    });
    expect(opened.app.shows("id:capture-silent")).toBe(false);
  });
});

describe("保存位置引导", () => {
  const DONE = "mobile.android.downloadFolderGuideDone";
  const isDone = ({ fake }: Opened) =>
    fake.argsOf<{ values: Record<string, unknown> }>("prefs.set").some(({ values }) => values[DONE] === true);
  const defaultDir = ({ fake }: Opened) => fake.core().snapshot.daemon.config.values["default_save_dir"];

  /** 主机的默认保存位置还是应用专属目录；样例里本来就有任务。 */
  const inAppDir = (hostId = "local") => (fake: FakeHost) => {
    const core = fake.core(hostId);
    const { daemon } = core.snapshot;
    const values = { ...daemon.config.values, default_save_dir: APP_DIR };
    core.replace({ ...core.snapshot, daemon: { ...daemon, config: { ...daemon.config, values } } });
  };

  /** 填好链接并按下开始。 */
  async function submit(options: OpenOptions): Promise<Opened> {
    const opened = await openNewTask(options);
    await openSheet(opened);
    await opened.app.paste("id:new-input", { text: LINK });
    await settle(opened);
    await start(opened);
    return opened;
  }

  async function pick({ app }: Opened): Promise<void> {
    await app.press("id:guide-pick");
    await app.press("id:folder-choose");
  }

  async function guided(...setup: readonly ((fake: FakeHost) => void)[]): Promise<Opened> {
    const opened = await submit({ before: (fake) => [inAppDir(), ...setup].forEach((step) => step(fake)) });
    await opened.app.waitFor("id:folder-guide");
    expect(opened.requests()).toEqual([]);
    return opened;
  }

  test("保存到 Download/FluxDown：不用逐级选，存为默认位置并接着下载", async () => {
    const opened = await guided();
    await opened.app.press("id:guide-shared");
    await sheetGone(opened);
    expect(defaultDir(opened)).toBe(SHARED_DIR);
    expect(isDone(opened)).toBe(true);
    expect(saveDirs(opened)).toEqual([SHARED_DIR]);
  });

  /** 没有「所有文件访问」，去授权后的结果由 `state` 决定。 */
  const lacksAccess = (state: "granted" | "denied") => (fake: FakeHost) => {
    let granted = false;
    fake.handlers["files.checkDirectory"] = () =>
      Promise.resolve({ writable: granted, needsAccess: !granted, removable: false, freeBytes: null });
    fake.handlers["permission.request"] = () => {
      granted = state === "granted";
      return Promise.resolve({ state });
    };
  };

  test("保存到 Download/FluxDown 还缺权限：授权后接着下载", async () => {
    const opened = await guided(lacksAccess("granted"));
    answer(opened, { agree: true });
    await opened.app.press("id:guide-shared");
    await sheetGone(opened);
    expect(saveDirs(opened)).toEqual([SHARED_DIR]);
  });

  test("保存到 Download/FluxDown 没有授权：引导回来，不改默认位置，也不下载", async () => {
    const opened = await guided(lacksAccess("denied"));
    answer(opened, { agree: true });
    await opened.app.press("id:guide-shared");
    await opened.until("保存位置没有更改");
    expect(opened.app.shows("id:folder-guide")).toBe(true);
    expect(defaultDir(opened)).toBe(APP_DIR);
    expect(isDone(opened)).toBe(false);
    expect(opened.requests()).toEqual([]);
  });

  test("选好文件夹：存为默认位置，接着开始这次下载", async () => {
    const opened = await guided(picks(MOVIES));
    await pick(opened);
    await sheetGone(opened);
    expect(defaultDir(opened)).toBe(MOVIES);
    expect(isDone(opened)).toBe(true);
    expect(saveDirs(opened)).toEqual([MOVIES]);
  });

  test("选的文件夹写不进去：写明原因，不改默认位置，也不下载", async () => {
    const opened = await guided(picks(MOVIES, { writable: false }));
    await pick(opened);
    await opened.until("无法保存到这个文件夹，请换一个。");
    expect(opened.app.shows("id:folder-guide")).toBe(true);
    expect(defaultDir(opened)).toBe(APP_DIR);
    expect(isDone(opened)).toBe(false);
    expect(opened.requests()).toEqual([]);
  });

  test("小屏大字号：写不进去的原因出现后，三个动作仍整个露在画面里", async () => {
    const [width, height] = [320, 568];
    const opened = await submit({
      before: (fake) => [inAppDir(), picks(MOVIES, { writable: false })].forEach((step) => step(fake)),
      open: { width, height, fontScale: 1.6 },
    });
    await opened.app.waitFor("id:folder-guide");
    await pick(opened);
    await opened.until("无法保存到这个文件夹，请换一个。");
    await settle(opened);
    expect(overflowing(opened, width)).toEqual([]);
    for (const id of ["id:guide-shared", "id:guide-pick", "id:guide-skip"]) {
      const button = opened.app.layout(id)!;
      expect(button.y).toBeGreaterThan(0);
      expect(button.y + button.height).toBeLessThanOrEqual(height);
    }
  });

  test("默认位置没有保存成功：不算完成，可以再选一次", async () => {
    const opened = await guided(picks(MOVIES), (fake) => fake.fail(METHOD.DAEMON_CONFIG_PATCH, new BridgeError("internal", "disk full"), 1));
    await pick(opened);
    await opened.until("保存位置没有更改");
    expect(isDone(opened)).toBe(false);
    expect(opened.requests()).toEqual([]);

    await pick(opened);
    await sheetGone(opened);
    expect(saveDirs(opened)).toEqual([MOVIES]);
  });

  test("从公共的 Download 开始选，引导先让开；没选就返回时它回来，不下载", async () => {
    const opened = await guided();
    const { app } = opened;
    await app.press("id:guide-pick");
    expect([app.shows("id:folder-sheet"), app.shows("id:folder-guide")]).toEqual([true, false]);
    expect(opened.says("内部存储 › Download")).toBe(true);
    await app.back();
    await app.waitFor("id:folder-guide");
    expect(app.shows("id:folder-sheet")).toBe(false);
    expect(opened.says("保存位置没有更改")).toBe(false);
    expect(isDone(opened)).toBe(false);
    expect(opened.requests()).toEqual([]);
  });

  test("暂时使用应用目录：接着下载到那里，以后不再问", async () => {
    const opened = await guided();
    await opened.app.press("id:guide-skip");
    await sheetGone(opened);
    expect(isDone(opened)).toBe(true);
    expect(defaultDir(opened)).toBe(APP_DIR);
    expect(saveDirs(opened)).toEqual([APP_DIR]);
  });

  test("关掉引导：不下载，内容还在，再按开始时仍会问", async () => {
    const opened = await guided();
    await opened.app.back();
    await opened.app.waitFor("id:folder-guide", { state: "gone" });
    expect(opened.app.value("id:new-input")).toBe(LINK);
    expect(isDone(opened)).toBe(false);
    expect(opened.requests()).toEqual([]);

    await start(opened);
    await opened.app.waitFor("id:folder-guide");
  });

  const SKIPPED: readonly (readonly [name: string, options: OpenOptions])[] = [
    ["默认位置已经换过", {}],
    ["以前选过或明确留用", { before: inAppDir(), params: { prefs: { [DONE]: true } } }],
    ["iOS", { before: inAppDir(), params: { platform: "ios", apiLevel: null } }],
  ];
  for (const [name, options] of SKIPPED) {
    test(`${name}：直接下载`, async () => {
      const opened = await submit(options);
      await sheetGone(opened);
      expect(opened.made()).toBe(1);
    });
  }

  test("下载到其他主机、或来源已经指定目录：用不到这部手机的默认位置，不问", async () => {
    const remote = await capture({}, { before: (fake) => [inAppDir(), inAppDir("nas")].forEach((step) => step(fake)) });
    await sendTo(remote, "nas");
    await settle(remote);
    await start(remote);
    await sheetGone(remote);
    expect(remote.made("nas")).toBe(1);

    const given = await capture({ saveDir: SOURCE_DIR, saveDirState: "ready" }, { before: inAppDir() });
    await start(given);
    await sheetGone(given);
    expect(saveDirs(given)).toEqual([SOURCE_DIR]);
  });
});
