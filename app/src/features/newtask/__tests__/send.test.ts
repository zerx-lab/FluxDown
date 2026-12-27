import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import { type LinkDispatchParams, METHOD } from "../../../shared/protocol";
import { LINK, LOGIN_PAGE, type Opened, type OpenOptions, openNewTask, openSheet, settle, sheetGone } from "./harness";

const A = "https://files.example/a.zip";
const B = "https://files.example/b.zip";
const C = "https://files.example/c.zip";

const LIVING_ROOM = "7f3a91c2";
const BEDROOM = "c0ffee01";

/** 填好链接并把「下载到」改成配对的设备，缺省为样例里的「客厅电脑」。 */
async function toDevice(text: string, fingerprints: readonly string[] = [LIVING_ROOM], probe?: OpenOptions["probe"]): Promise<Opened> {
  const opened = await openNewTask({
    probe,
    before: (fake) => {
      const core = fake.core();
      const [sample] = core.snapshot.linkedDevices;
      const added = { ...sample!, fingerprint: BEDROOM, name: "卧室电脑" };
      core.replace({ ...core.snapshot, linkedDevices: [...core.snapshot.linkedDevices, added] });
      core.respond(METHOD.AGENT_LINK_DISPATCH, () => ({ taskId: "there" }));
    },
  });
  await openSheet(opened);
  await opened.app.paste("id:new-input", { text });
  await opened.app.press("id:new-destination");
  await opened.app.waitFor("id:destination-sheet");
  for (const fingerprint of fingerprints) await opened.app.press(`id:destination-link:${fingerprint}`);
  await opened.app.press("id:destination-sheet >> role:button[关闭]");
  await opened.app.waitFor("id:destination-sheet", { state: "gone" });
  await settle(opened);
  return opened;
}

const dispatched = ({ fake }: Opened) => fake.argsOf<LinkDispatchParams>(METHOD.AGENT_LINK_DISPATCH);
const sentTo = (opened: Opened): string[] => dispatched(opened).map(({ url }) => url);
const reached = (opened: Opened): string[] => dispatched(opened).map(({ fingerprint }) => fingerprint);

describe("发给主机", () => {
  test("确定没有发出时如实说明，不说成可能已经添加；重试只建一份", async () => {
    const opened = await openNewTask();
    await openSheet(opened);
    await opened.app.paste("id:new-input", { text: A });
    await settle(opened);
    opened.fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("unavailable", "session closed", { dispatchNotDelivered: true }));
    await opened.app.press("id:new-start-button");
    await opened.app.waitFor("id:new-reason");
    expect(opened.app.texts("id:new-reason").join()).toContain("这次操作没有发出");
    expect(opened.app.value("id:new-input")).toBe(A);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.made()).toBe(1);
  });
});

describe("发给设备", () => {
  test("输入保留，写明不会带上的选项，发完说明去了哪里（#915）", async () => {
    const opened = await toDevice(`curl '${A}' -H 'Referer: https://site.example/'`);
    expect(opened.app.value("id:new-input")).toBe(A);
    expect(opened.app.texts("id:new-destination").join()).toContain("来源页");
    expect(opened.app.shows("id:new-later")).toBe(false);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(sentTo(opened)).toEqual([A]);
    expect(opened.requests()).toEqual([]);
    await opened.until("已发送到客厅电脑");
  });

  test("Cookie 不会带给设备，它拿到的就是登录页，所以仍说明这是网页", async () => {
    const opened = await toDevice(`curl '${A}' -b 'sid=1'`, [LIVING_ROOM], () => LOGIN_PAGE);
    expect(opened.says("这是网页，不是文件")).toBe(true);
  });

  test("没有送到的留在表单并写明原因，重试只发这一条", async () => {
    const opened = await toDevice(`${A}\n${B}`);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("unavailable", "offline", { dispatchNotDelivered: true }));
    await opened.app.press("id:new-start-button");
    await opened.app.waitFor("id:new-reason");
    expect(opened.app.value("id:new-input")).toBe(A);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(sentTo(opened)).toEqual([A, B, A]);
  });

  test("送到过的链接又填一次，就再发一次", async () => {
    const opened = await toDevice(`${A}\n${B}`);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("unavailable", "offline", { dispatchNotDelivered: true }));
    await opened.app.press("id:new-start-button");
    await opened.app.waitFor("id:new-reason");
    // 第一条失败留在表单，第二条已经送到。
    await opened.app.paste("id:new-input", { text: `\n${B}` });
    await settle(opened);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(sentTo(opened)).toEqual([A, B, A, B]);
  });

  test("发给两台：重试与重新发送都只发给没有成功的那台", async () => {
    const opened = await toDevice(A, [LIVING_ROOM, BEDROOM]);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("unavailable", "offline", { dispatchNotDelivered: true }));
    await opened.app.press("id:new-start-button");
    await opened.app.waitFor("id:new-reason");
    const [failed, sent] = reached(opened);
    expect(new Set([failed, sent])).toEqual(new Set([LIVING_ROOM, BEDROOM]));
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("timeout", "no receipt"));
    await opened.app.press("id:new-start-button");
    await opened.until("1 个链接可能已经送到");
    expect(reached(opened)).toEqual([failed!, sent!, failed!]);
    await opened.app.press("role:button[重新发送]");
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(reached(opened)).toEqual([failed!, sent!, failed!, failed!]);
    await opened.until("已发送到 2 台设备");
  });

  test("没有回音的不自动重发；用户要求重新发送才再发一次", async () => {
    const opened = await toDevice(`${A}\n${B}`);
    opened.fake.fail(METHOD.AGENT_LINK_DISPATCH, new BridgeError("timeout", "no receipt"));
    await opened.app.press("id:new-start-button");
    await opened.until("1 个链接可能已经送到");
    expect(opened.app.value("id:new-input")).toBe("");
    expect(sentTo(opened)).toEqual([A, B]);
    await opened.app.press("role:button[重新发送]");
    expect(opened.app.value("id:new-input")).toBe(A);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(sentTo(opened)).toEqual([A, B, A]);
  });

  test("逐条发送时能看到进度并停下，没有发出的留在表单", async () => {
    const opened = await toDevice([A, B, C].join("\n"));
    opened.fake.hold(METHOD.AGENT_LINK_DISPATCH);
    await opened.app.press("id:new-start-button");
    await opened.until("正在发送 0/3");
    await opened.app.press("id:new-stop");
    await opened.until("已停止发送");
    expect(opened.app.value("id:new-input")).toBe(`${B}\n${C}`);
    expect(opened.says("1 个链接可能已经送到")).toBe(true);
    expect(sentTo(opened)).toEqual([A]);
  });
});

describe("主机很久不回应", () => {
  test("可以先关掉面板；没有成功时提示原因，点「查看」内容还在", async () => {
    const opened = await openNewTask();
    await openSheet(opened);
    await opened.app.paste("id:new-input", { text: LINK });
    await settle(opened);
    opened.fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("timeout", "no reply"), 2);
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    release();
    await opened.until("不确定是否已经添加");
    await opened.app.press("role:button[查看]");
    await opened.app.waitFor("id:new-input");
    expect(opened.app.value("id:new-input")).toBe(LINK);
  });

  test("关掉面板之后才建好：提示并高亮，草稿不再留着", async () => {
    const opened = await openNewTask();
    await openSheet(opened);
    await opened.app.paste("id:new-input", { text: LINK });
    await settle(opened);
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    release();
    await opened.until("高亮新任务");
    expect(opened.made()).toBe(1);
    await openSheet(opened);
    expect(opened.app.value("id:new-input")).toBe("");
  });
});
