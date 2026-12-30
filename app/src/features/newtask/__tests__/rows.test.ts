// 识别结果的行：改名随时生效，大小与查不到的原因，没用上的文字，提交期间不能改。
import { describe, expect, test } from "nsh/test";
import { sampleCapture } from "../../../bridge";
import { METHOD } from "../../../shared/protocol";
import { LINK, type Opened, openNewTask, openSheet, openWith, settle, sheetGone } from "./harness";

const UNAVAILABLE = "暂时无法预先获取文件信息";

/** 点铅笔，在主名后面接着输入，不按回车也不离开输入框。 */
async function typeName({ app }: Opened, added: string): Promise<void> {
  await app.press("id:new-rename");
  await app.waitFor("id:new-name");
  await app.type("id:new-name", added);
}

const sentName = (opened: Opened): string | undefined => opened.requests()[0]!.items[0]!.fileName;

describe("改名", () => {
  test("输入后直接开始，用的是新名字，扩展名还在", async () => {
    const opened = await openWith(LINK);
    await typeName(opened, "-新版");
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(sentName(opened)).toBe("ubuntu-新版.iso");
  });

  test("输入后直接点「稍后」", async () => {
    const opened = await openWith(LINK);
    await typeName(opened, "-新版");
    await opened.app.press("id:new-later");
    await sheetGone(opened);
    expect(sentName(opened)).toBe("ubuntu-新版.iso");
  });

  test("输入后关掉面板，再打开还是新名字", async () => {
    const opened = await openWith(LINK);
    await typeName(opened, "-新版");
    await opened.app.press("id:new-task-sheet >> role:button[关闭]");
    await sheetGone(opened);
    await openSheet(opened);
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(sentName(opened)).toBe("ubuntu-新版.iso");
  });

  test("主名与扩展名分开改；恢复自动名称后由主机决定", async () => {
    const opened = await openWith(LINK);
    const { app } = opened;
    await app.press("id:new-rename");
    await app.waitFor("id:new-name");
    expect(app.value("id:new-name")).toBe("ubuntu");
    expect(app.value("id:new-extension")).toBe("iso");
    expect(app.shows("id:new-name-restore")).toBe(false);
    await app.clear("id:new-extension");
    await app.type("id:new-extension", "img");
    expect(opened.says("其他应用可能打不开")).toBe(true);
    await app.press("id:new-name-done");
    expect(app.texts("id:new-link").join()).toContain("ubuntu.img");

    await app.press("id:new-rename");
    await app.waitFor("id:new-name-restore");
    await app.press("id:new-name-restore");
    expect(app.value("id:new-extension")).toBe("iso");
    await app.press("id:new-start-button");
    await sheetGone(opened);
    expect(sentName(opened)).toBe("");
  });
});

describe("大小与查不到的原因", () => {
  /** 外部唤起带来的一条链接。 */
  const captured = async (size: number | null, httpStatus: number | undefined, cookies: string | null = null): Promise<string> => {
    const opened = await openNewTask({ probe: () => ({ verdict: "unknown", httpStatus }) });
    await opened.app.host.send("capture", sampleCapture({ id: "c1", links: [{ url: LINK, fileName: null, size }], cookies }));
    await opened.app.waitFor("id:new-link");
    await settle(opened);
    return opened.app.texts("id:new-link").join();
  };

  test("来源给出大小时显示它，不再说无法获取", async () => {
    const row = await captured(5 * 1024 * 1024, undefined);
    expect(row).toMatch(/5(\.0+)?\u00a0MB/);
    expect(row).not.toContain(UNAVAILABLE);
  });

  test("主机查到的大小优先", async () => {
    const opened = await openNewTask({ probe: () => ({ totalBytes: 7 * 1024 * 1024 }) });
    await opened.app.host.send("capture", sampleCapture({ id: "c1", links: [{ url: LINK, fileName: null, size: 5 * 1024 * 1024 }] }));
    await opened.app.waitFor("id:new-link");
    await settle(opened);
    expect(opened.app.texts("id:new-link").join()).toMatch(/7(\.0+)?\u00a0MB/);
  });

  for (const [status, text] of [
    [404, "链接可能已失效（404）"],
    [410, "链接可能已失效（410）"],
    [403, "网站拒绝了查询（403），可能要先登录"],
    [503, "网站暂时出错（503）"],
    [0, "网站暂时没有回应，仍可开始下载"],
    [405, UNAVAILABLE],
    [501, UNAVAILABLE],
    [undefined, UNAVAILABLE],
  ] as const) {
    test(`状态码 ${status ?? "缺失"}：${text}，仍能下载`, async () => {
      const opened = await openWith(LINK, { probe: () => ({ verdict: "unknown", httpStatus: status }) });
      expect(opened.app.texts("id:new-link").join()).toContain(text);
      expect(opened.app.enabled("id:new-start-button")).toBe(true);
    });
  }

  test("请求自己带着 Cookie 时，403 不说要登录", async () => {
    const row = await captured(null, 403, "sid=1");
    expect(row).toContain(UNAVAILABLE);
    expect(row).not.toContain("登录");
  });
});

test("一行里多出来的文字写明没有当作链接，不算无法下载", async () => {
  const opened = await openWith("https://files.example/My Holiday Video.mp4");
  await opened.until("这些文字没有当作链接");
  expect(opened.says("Holiday Video.mp4")).toBe(true);
  expect(opened.says("行无法下载")).toBe(false);
});

test("提交期间不能改内容、改名或移除", async () => {
  const opened = await openWith(`${LINK}\nhttps://files.example/b.zip`);
  const { app, fake } = opened;
  const release = fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
  await app.press("id:new-start-button");
  for (const control of ["id:new-input", "id:paste", "id:new-clear", "role:button[移除「b.zip」]", "role:button[b.zip]"]) {
    expect([control, app.enabled(control)]).toEqual([control, false]);
  }
  release();
  await sheetGone(opened);
});

test("改名的输入框开着时提交，途中同样不能改", async () => {
  const opened = await openWith(LINK);
  await typeName(opened, "-新版");
  const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
  await opened.app.press("id:new-start-button");
  for (const control of ["id:new-name", "id:new-extension", "id:new-name-restore"]) {
    expect([control, opened.app.enabled(control)]).toEqual([control, false]);
  }
  release();
  await sheetGone(opened);
});

describe("发给其他设备的视频流", () => {
  const HINT = "对方设备认不出这个视频";
  const send = async (url: string): Promise<Opened> => {
    const opened = await openNewTask();
    await opened.app.host.send("capture", sampleCapture({ id: "c1", links: [{ url, fileName: null, size: null }], hlsHint: true }));
    await opened.app.waitFor("id:new-destination");
    expect(opened.says(HINT)).toBe(false);
    await opened.app.press("id:new-destination");
    await opened.app.waitFor("id:destination-sheet");
    await opened.app.press("id:destination-link:7f3a91c2");
    await settle(opened);
    return opened;
  };

  test("地址看不出是视频流时提醒", async () => {
    expect((await send("https://media.example/play/7f3a")).says(HINT)).toBe(true);
  });

  test("有播放列表后缀的不提醒", async () => {
    expect((await send("https://media.example/live.m3u8?t=1")).says(HINT)).toBe(false);
    expect((await send("https://media.example/live.mpd")).says(HINT)).toBe(false);
  });
});

test("「下载到」的单选项把选中状态写在按钮上，勾不单独读出", async () => {
  const { app } = await openWith(LINK);
  await app.press("id:new-destination");
  await app.waitFor("id:destination-sheet");
  expect(app.accessibility("id:destination-local")?.selected).toBe(true);
  expect(app.accessibility("id:destination-nas")?.selected).toBe(false);
  expect(app.shows("label:已选中")).toBe(false);
});
