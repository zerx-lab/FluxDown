import { describe, expect, test } from "nsh/test";
import { BridgeError, sampleCapture } from "../../../bridge";
import { METHOD } from "../../../shared/protocol";
import { LINK, LOGIN_PAGE, openNewTask, openSheet, openWith, settle, sheetGone } from "./harness";

const lines = (count: number): string => Array.from({ length: count }, (_, index) => `https://files.example/p/${index}.bin`).join("\n");

/** 样例主机里已经完成的任务。 */
const KNOWN = "https://images.example.com/2026/aurora-over-tromso.jpg";

/** 把地址包成迅雷链接，去掉末尾的 `=`：网上常见这种写法。 */
const thunder = (url: string): string => `thunder://${btoa(`AA${url}ZZ`).replace(/=+$/, "")}`;

describe("开始下载", () => {
  test("复制链接后点两下就开始，面板收起，新任务高亮一次", async () => {
    const opened = await openNewTask({ clipboard: LINK });
    await openSheet(opened);
    await opened.app.press("id:new-paste-start");
    await sheetGone(opened);
    expect(opened.requests().map(({ items }) => items.map((item) => item.url))).toEqual([[LINK]]);
    await opened.until("高亮新任务");
    await opened.app.clock!.runFor(3000);
    expect(opened.says("高亮新任务")).toBe(false);
  });

  test("粘贴的是普通文字时不建任务，写明哪一行认不出", async () => {
    const opened = await openNewTask({ clipboard: "记得买牛奶" });
    await openSheet(opened);
    await opened.app.press("id:new-paste-start");
    await opened.until("没有找到链接");
    expect(opened.requests()).toEqual([]);
    expect(opened.app.enabled("id:new-start-button")).toBe(false);
  });

  test("键盘弹出时主按钮整个露在键盘上方", async () => {
    const opened = await openWith(LINK, { open: { width: 390, height: 844, clock: {} } });
    await opened.app.setKeyboardHeight(336);
    await opened.app.clock!.runFor(600);
    const button = opened.app.layout("id:new-start-button")!;
    expect(button.y + button.height).toBeLessThanOrEqual(844 - 336);
    expect(button.clipped).toBe(false);
  });

  test("连按两次只提交一次", async () => {
    const opened = await openWith(LINK);
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    expect(opened.app.enabled("id:new-start-button")).toBe(false);
    release();
    await sheetGone(opened);
    expect(opened.made()).toBe(1);
  });

  test("没有回应时沿用同一编号再试，不会建出两份", async () => {
    const opened = await openWith(LINK);
    opened.fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("timeout", "no reply", { retryable: true }), 2);
    await opened.app.press("id:new-start-button");
    await opened.until("再试一次不会重复添加");
    expect(opened.app.value("id:new-input")).toBe(LINK);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    const ids = opened.fake.argsOf<{ batchId: string }>(METHOD.DAEMON_TASK_CREATE_MANY).map(({ batchId }) => batchId);
    expect(ids.length).toBe(3);
    expect(new Set(ids).size).toBe(1);
    expect(opened.made()).toBe(1);
  });

  test("「稍后」建为暂停，并说明它还没有开始", async () => {
    const opened = await openWith(LINK);
    await opened.app.press("id:new-later");
    await sheetGone(opened);
    expect(opened.requests()[0]!.common.startPaused).toBe(true);
    await opened.until("已添加，尚未开始");
    await opened.app.press("role:button[查看]");
    await opened.until("任务 new-1");
  });

  test("不在下载页时补一句提示", async () => {
    const opened = await openNewTask({ clipboard: LINK });
    await opened.app.press("role:tab[订阅]");
    await openSheet(opened);
    await opened.app.press("id:new-paste-start");
    await sheetGone(opened);
    await opened.until("已开始下载");
  });
});

describe("识别结果", () => {
  test("单个链接显示主机给出的文件名与大小（#1478）", async () => {
    const opened = await openWith("https://files.example/dl?id=7", { probe: () => ({ fileName: "报告.pdf", totalBytes: 5 * 1024 * 1024 }) });
    expect(opened.says("报告.pdf")).toBe(true);
    expect(opened.says("5\u00a0MB") || opened.says("5.0\u00a0MB")).toBe(true);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    // 查到的名字只作显示，不当作用户改过名。
    expect(opened.requests()[0]!.items[0]!.fileName).toBe("");
  });

  test("网站不回答时说一句，照样能下载", async () => {
    const opened = await openWith(LINK, { probe: () => ({ verdict: "unknown" }) });
    expect(opened.says("暂时无法预先获取文件信息，不影响开始下载。")).toBe(true);
    expect(opened.app.enabled("id:new-start-button")).toBe(true);
  });

  test("主机没有查成时也一样", async () => {
    const opened = await openNewTask();
    opened.fake.fail(METHOD.DAEMON_LINK_PROBE, new BridgeError("unavailable", "no reply"), Number.POSITIVE_INFINITY);
    await openSheet(opened);
    await opened.app.paste("id:new-input", { text: LINK });
    await settle(opened);
    expect(opened.says("暂时无法预先获取文件信息，不影响开始下载。")).toBe(true);
    expect(opened.app.enabled("id:new-start-button")).toBe(true);
  });

  test("是文件但没有给出大小时写大小未知", async () => {
    const opened = await openWith(LINK, { probe: () => ({ totalBytes: 0 }) });
    expect(opened.says("大小未知 · files.example")).toBe(true);
  });

  test("查到的是登录页时，不把它的名字和大小当成文件的", async () => {
    const opened = await openWith("https://files.example/dl?id=7", { probe: () => LOGIN_PAGE });
    expect(opened.app.texts("id:new-link").join()).not.toContain("login.html");
    expect(opened.app.texts("id:new-link").join()).not.toContain("KB");
  });

  test("请求带 Cookie、主机没带它查到登录页时，不说这是网页，照常提交", async () => {
    const opened = await openWith(`curl '${LINK}' -b 'sid=1'`, { probe: () => LOGIN_PAGE });
    expect(opened.says("暂时无法预先获取文件信息，不影响开始下载。")).toBe(true);
    expect(opened.says("这是网页，不是文件")).toBe(false);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.requests()[0]!.common.cookies).toBe("sid=1");
  });

  test("没有 .m3u8 后缀的播放列表按视频流提交，并能看到输出格式（#1446 #1371）", async () => {
    const opened = await openWith("https://media.example/play/7f3a", {
      probe: () => ({ mime: "application/vnd.apple.mpegurl", totalBytes: 1234 }),
    });
    expect(opened.says("视频流")).toBe(true);
    await opened.app.press("id:new-options");
    await opened.app.waitFor("id:new-container");
    expect(opened.app.texts("id:new-container")[0]).toContain("MP4");
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.requests()[0]!.items[0]!.hlsHint).toBe(true);
  });

  test("句子里的迅雷链接换成真实地址，照常显示文件名与大小", async () => {
    const real = "https://files.example/dl?id=70";
    const opened = await openWith(`片源：${thunder(real)}。`, { probe: () => ({ fileName: "报告.pdf", totalBytes: 5 * 1024 * 1024 }) });
    expect(opened.app.value("id:new-input")).toBe(real);
    expect(opened.says("报告.pdf")).toBe(true);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.requests().map(({ items }) => items.map((item) => item.url))).toEqual([[real]]);
  });

  test("迅雷链接与命令里的方括号不当成编号范围，空格与 GBK 文件名按字节转义", async () => {
    const opened = await openWith(
      [
        thunder("https://files.example/a[1-3].zip"),
        thunder("https://files.example/\xD6\xD0 1.zip"),
        "aria2c 'https://files.example/b[1-3].zip'",
      ].join("\n"),
    );
    expect(opened.says("3 个链接")).toBe(true);
    expect(opened.app.value("id:new-input")).toBe(
      "https://files.example/a[1-3].zip\nhttps://files.example/%D6%D0%201.zip\nhttps://files.example/b[1-3].zip",
    );
  });

  test("解不开的迅雷链接只说明一次，它的选项行不影响别的链接", async () => {
    const opened = await openWith(`${LINK}\nthunder://QUFodHRw\n  out=other.zip`);
    await opened.until("迅雷链接不完整");
    expect(opened.says("1 行无法下载")).toBe(true);
    expect(opened.app.count("id:new-link")).toBe(1);
    expect(opened.app.texts("id:new-link").join()).not.toContain("other.zip");
  });

  test("2000 个链接只建看得见的行，并合并重复", async () => {
    const opened = await openWith(`${lines(2000)}\nhttps://files.example/p/0.bin`);
    expect(opened.says("2000 个链接")).toBe(true);
    expect(opened.says("已略过 1 个重复")).toBe(true);
    expect(opened.app.count("id:new-link")).toBeLessThan(10);
    await opened.app.press("id:new-show-all");
    await opened.app.waitFor("id:all-links-sheet");
    expect(opened.app.count("id:new-link")).toBeLessThan(80);
  });

  test("多个链接可以逐个移除和改名", async () => {
    const opened = await openWith(lines(3));
    await opened.app.press("role:button[移除「1.bin」]");
    await opened.until("2 个链接");
    await opened.app.press("id:new-link >> text:0.bin");
    await opened.app.waitFor("id:new-name");
    await opened.app.type("id:new-name", "-first");
    await opened.app.submit("id:new-name");
    await opened.until("0-first.bin");
  });

  test("改名改到一半删掉链接再粘贴同一条：不接着显示旧名字", async () => {
    const opened = await openWith(lines(2));
    await opened.app.press("id:new-link >> text:0.bin");
    await opened.app.waitFor("id:new-name");
    await opened.app.type("id:new-name", "-first");
    await opened.app.clear("id:new-input");
    await opened.app.waitFor("id:new-link", { state: "gone" });
    await opened.app.paste("id:new-input", { text: lines(2) });
    await opened.app.waitFor("id:new-link >> text:0.bin");
    expect(opened.app.count("id:new-name")).toBe(0);
  });

  test("完整清单里改名改到一半滚走再滚回：输入框和草稿只跟着原来那条链接", async () => {
    const opened = await openWith(lines(200));
    await opened.app.press("id:new-show-all");
    await opened.app.waitFor("id:all-links-sheet");
    await opened.app.press("id:all-links >> text:0.bin");
    await opened.app.waitFor("id:new-name");
    await opened.app.type("id:new-name", "-first");
    await opened.app.scroll("id:all-links", 4000);
    await opened.app.scroll("id:all-links", -4000);
    expect(opened.app.value("id:new-name")).toBe("0-first");
  });

  test("已在列表里的链接：矮屏不滚动也看得到是哪个任务，主按钮改为再下载一份（#1313）", async () => {
    const opened = await openNewTask({ open: { width: 360, height: 640, clock: {} } });
    opened.fake.core().respond(METHOD.DAEMON_TASK_CREATE, () => ({ taskId: "t-again" }));
    await openSheet(opened);
    await opened.app.setKeyboardHeight(280);
    await opened.app.paste("id:new-input", { text: KNOWN });
    await settle(opened);
    expect(opened.app.texts("id:new-reason").join()).toContain("aurora-over-tromso.jpg · 已完成");
    expect(opened.app.layout("id:new-remedy")!.clipped).toBe(false);
    await opened.app.press("role:button[再下载一份]");
    await sheetGone(opened);
    expect(opened.fake.argsOf<{ freshDownload: boolean }>(METHOD.DAEMON_TASK_CREATE)[0]!.freshDownload).toBe(true);
    expect(opened.requests()).toEqual([]);
  });

  test("提示还没出来就点了开始：不再建一份，先说明已经有了", async () => {
    const opened = await openNewTask();
    await openSheet(opened);
    await opened.app.paste("id:new-input", { text: KNOWN });
    await opened.app.press("role:button[开始下载]");
    await opened.until("下载列表里已有这个链接");
    expect(opened.requests()).toEqual([]);
    await opened.app.press("role:button[查看任务]");
    await sheetGone(opened);
  });

  test("冷启动时链接先到，连上之后同样提示重复", async () => {
    let connect = () => {};
    const opened = await openNewTask({
      before: (fake) => {
        connect = fake.hold("session.open");
      },
    });
    await opened.app.host.send("capture", sampleCapture({ id: "c1", links: [{ url: KNOWN, fileName: null, size: null }] }));
    await opened.app.waitFor("id:new-input");
    await settle(opened);
    expect(opened.app.enabled("id:new-start-button")).toBe(false);
    connect();
    await opened.until("下载列表里已有这个链接");
  });

  test("种子文件由登记的来源挑选和提交", async () => {
    const opened = await openNewTask({
      before: (fake) => {
        fake.handlers["files.pickTorrents"] = () => Promise.resolve({ files: [{ token: "a1", name: "debian.torrent", size: 4096 }] });
      },
    });
    await opened.app.press("挑文件新建");
    await opened.until("debian.torrent");
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.fake.argsOf<{ tokens: string[] }>("files.submitTorrents")[0]!.tokens).toEqual(["a1"]);
    expect(opened.requests()).toEqual([]);
  });
});

describe("更多选项", () => {
  test("单线程、限速写进任务，改过几项写在标题上（#1384）", async () => {
    const opened = await openWith(LINK);
    await opened.app.press("id:new-options");
    await opened.app.press("id:new-threads");
    await opened.app.waitFor("id:new-threads-sheet");
    await opened.app.press("role:radio[1]");
    await opened.app.waitFor("id:new-threads-sheet", { state: "gone" });
    await opened.app.type("id:new-limit", "512");
    expect(opened.app.texts("id:new-options")[0]).toContain("已改 2 项");
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.requests()[0]!.common.segments).toBe(1);
    expect(opened.fake.argsOf<{ properties?: { downloadLimitBps?: number } }>(METHOD.DAEMON_TASK_EDIT).length).toBe(1);
  });

  test("主机默认单线程时，新建下载一开始就是单线程（#1384）", async () => {
    const opened = await openWith(LINK, {
      before: (fake) => {
        const core = fake.core();
        const { daemon } = core.snapshot;
        const queues = daemon.queues.map((queue) => ({ ...queue, defaultSegments: 0 }));
        const config = { ...daemon.config, values: { ...daemon.config.values, default_segments: "1" } };
        core.replace({ ...core.snapshot, daemon: { ...daemon, queues, config } });
      },
    });
    await opened.app.press("id:new-options");
    expect(opened.app.texts("id:new-threads").join()).toContain("1");
    expect(opened.app.texts("id:new-options")[0]).not.toContain("已改");
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.requests()[0]!.common.segments).toBe(1);
  });

  test("限速没有设好时说明任务已经在下载", async () => {
    const opened = await openWith(LINK);
    opened.fake.fail(METHOD.DAEMON_TASK_EDIT, new BridgeError("conflict", "busy"), Number.POSITIVE_INFINITY);
    await opened.app.press("id:new-options");
    await opened.app.type("id:new-limit", "512");
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    await opened.until("下载已开始，但限速没有设好");
  });

  test("cURL 命令拆成链接与请求信息，Cookie 不进草稿", async () => {
    const opened = await openWith(`curl '${LINK}' -H 'Referer: https://site.example/' -b 'sid=secret-cookie'`);
    expect(opened.app.value("id:new-input")).toBe(LINK);
    expect(opened.app.texts("id:new-options")[0]).toContain("已改 2 项");
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    await opened.app.clock!.runFor(2000);
    expect(JSON.stringify(opened.fake.argsOf("prefs.set"))).not.toContain("secret-cookie");
    await openSheet(opened);
    expect(opened.app.value("id:new-input")).toBe(LINK);
    expect(opened.says("Cookie、请求头和密码不存入草稿")).toBe(true);
  });

  test("填错的校验值指出来，不提交", async () => {
    const opened = await openWith(LINK);
    await opened.app.press("id:new-options");
    await opened.app.type("id:new-checksum", "abc");
    await opened.app.press("id:new-start-button");
    await opened.until("认不出这个校验值");
    expect(opened.requests()).toEqual([]);
  });
});

describe("草稿与剪贴板", () => {
  test("没有提交的内容下次恢复，「清空」后不再出现", async () => {
    const opened = await openWith(lines(2));
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    await openSheet(opened);
    expect(opened.app.value("id:new-input")).toBe(lines(2));
    expect(opened.says("已恢复上次的内容")).toBe(true);
    await opened.app.press("id:new-clear");
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    await openSheet(opened);
    expect(opened.app.value("id:new-input")).toBe("");
  });

  test("打开时不读剪贴板；Android 开了偏好才读，普通文字不填（#1171）", async () => {
    const quiet = await openNewTask({ clipboard: LINK });
    await openSheet(quiet);
    await settle(quiet);
    expect(quiet.fake.argsOf("clipboard.read")).toEqual([]);

    const filled = await openNewTask({ clipboard: `${LINK}\n${LINK}2`, params: { prefs: { "mobile.clipboard_on_new": true } } });
    await openSheet(filled);
    await filled.app.waitUntil(() => filled.app.value("id:new-input") !== "");
    expect(filled.app.value("id:new-input")).toBe(`${LINK}\n${LINK}2`);

    const text = await openNewTask({ clipboard: "明天见", params: { prefs: { "mobile.clipboard_on_new": true } } });
    await openSheet(text);
    await settle(text);
    expect(text.app.value("id:new-input")).toBe("");
  });
});
