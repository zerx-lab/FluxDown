import { describe, type Dialog, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import type { RemoteCommandParams, RemoteDispatchParams } from "../../../shared/protocol";
import { cloudDevice, CONNECTED, linked, type Opened, type OpenOptions, openPairing, remoteTask } from "../../pairing/__tests__/harness";

const commands = ({ fake }: Opened) => fake.argsOf<RemoteCommandParams>("agent.remote.command");
const dispatched = ({ fake }: Opened) => fake.argsOf<RemoteDispatchParams>("agent.remote.dispatch");

const fixture = "../../pairing/__tests__/fixtures/pairing.tsx";

async function openCloud(agent: NonNullable<OpenOptions["agent"]> = {}, options: OpenOptions = {}): Promise<Opened> {
  const opened = await openPairing({
    fixture,
    agent: { cloudDevices: [cloudDevice()], cloudConnection: CONNECTED, ...agent },
    ...options,
  });
  opened.core.respond("agent.remote.command", () => ({ ok: true }));
  opened.core.respond("agent.remote.dispatch", () => ({ task: remoteTask("new") }));
  await opened.app.press("打开云设备");
  await opened.app.waitFor("id:device-dispatch");
  return opened;
}

/** 在确认框里按 `button`，返回出现过的确认框。 */
function answer({ app }: Opened, button: string): Dialog[] {
  const dialogs: Dialog[] = [];
  app.onDialog((dialog) => {
    dialogs.push(dialog);
    return button;
  });
  return dialogs;
}

describe("远程任务", () => {
  test("暂停送出后写明等待确认，设备回应后恢复正常", async () => {
    const opened = await openCloud({ remoteTasks: [remoteTask("a")] });
    await opened.app.press("role:button[暂停 a.iso]");
    await opened.until("等待「办公室电脑」确认");
    expect(commands(opened)).toEqual([{ taskId: "a", action: "pause" }]);
    opened.core.replace({ ...opened.core.snapshot, remoteTasks: [remoteTask("a", { status: "paused" })] });
    await opened.app.waitFor("role:button[继续 a.iso]");
    expect(opened.says("确认")).toBe(false);
  });

  test("失败原因与本机的任务同一套说法，不写主机的原文", async () => {
    const error = "error sending request: operation timed out [net:dns]";
    const { says, until } = await openCloud({ remoteTasks: [remoteTask("a", { status: "failed", error })] });
    await until("找不到服务器");
    expect([says("[net:"), says("timed out")]).toEqual([false, false]);
  });

  test("断线时不说成功也不说失败", async () => {
    const opened = await openCloud({ remoteTasks: [remoteTask("a")] });
    opened.fake.fail("agent.remote.command", new BridgeError("timeout", "no reply", { retryable: true }));
    await opened.app.press("role:button[暂停 a.iso]");
    await opened.until("不确定命令有没有送达");
    expect(opened.says("还没有确认")).toBe(true);
  });

  test("账号服务没有答复：同样不说失败；确定没送出的照实说", async () => {
    const opened = await openCloud({ remoteTasks: [remoteTask("a")] });
    const failWith = (reason: string) =>
      opened.fake.fail("agent.remote.command", new BridgeError("unavailable", "cloud", { reason, retryable: true }));
    failWith("cloudUnreachable");
    await opened.app.press("role:button[暂停 a.iso]");
    await opened.until("网络请求失败");
    expect(opened.says("还没有确认")).toBe(false);
    failWith("dispatchDeliveryUncertain");
    await opened.app.press("role:button[暂停 a.iso]");
    await opened.until("不确定命令有没有送达");
    expect(opened.says("还没有确认")).toBe(true);
  });

  test("设备还没接收的任务不能暂停，仍可以删除", async () => {
    const opened = await openCloud({ remoteTasks: [remoteTask("a", { status: "pending" })] });
    expect(opened.app.shows("role:button[暂停 a.iso]")).toBe(false);
    await opened.app.press("id:remote-a");
    await opened.app.waitFor("id:remote-task-delete");
    expect(opened.app.shows("id:remote-task-pause")).toBe(false);
  });

  test("账号设备离线：不能暂停，仍可以下发", async () => {
    const opened = await openCloud({ cloudDevices: [cloudDevice({ isOnline: false })], remoteTasks: [remoteTask("a")] });
    expect(opened.says("上线后才会开始下载")).toBe(true);
    expect(opened.says("最后回报：下载中")).toBe(true);
    expect(opened.app.enabled("role:button[暂停 a.iso]")).toBe(false);
    expect(opened.app.enabled("id:device-dispatch")).toBe(true);
  });

  test("设备离线时也能重试，写明上线后开始", async () => {
    const opened = await openCloud({ cloudDevices: [cloudDevice({ isOnline: false })], remoteTasks: [remoteTask("a", { status: "failed" })] });
    await opened.app.press("role:button[重试 a.iso]");
    await opened.until("已向办公室电脑发送 1 个任务");
    expect(dispatched(opened).length).toBe(1);
  });

  /** 打开任务面板点「删除」，等命令发出。 */
  async function removeTask({ app, ...opened }: Opened): Promise<void> {
    await app.press("id:remote-a");
    await app.waitFor("id:remote-task-delete");
    await app.press("id:remote-task-delete");
    await app.waitUntil(() => commands({ app, ...opened }).length === 1);
  }

  test("设备离线：只能删除记录，写明下载完的文件会保留", async () => {
    const opened = await openCloud({ cloudDevices: [cloudDevice({ isOnline: false })], remoteTasks: [remoteTask("a")] });
    const dialogs = answer(opened, "删除记录");
    await removeTask(opened);
    expect(dialogs[0]?.message).toContain("命令现在送不到「办公室电脑」");
    expect(dialogs[0]?.message).toContain("已下载完的文件会保留");
    expect(dialogs[0]?.buttons).toEqual(["取消", "删除记录"]);
    expect(commands(opened)).toEqual([{ taskId: "a", action: "delete", deleteFiles: false }]);
  });

  test("任务已结束：设备在线也只能删除记录，文件留在那台设备上", async () => {
    const opened = await openCloud({ remoteTasks: [remoteTask("a", { status: "completed" })] });
    const dialogs = answer(opened, "删除记录");
    await removeTask(opened);
    expect(dialogs[0]?.message).toBe("只删除这里的记录，「办公室电脑」上的文件会保留。");
    expect(dialogs[0]?.buttons).toEqual(["取消", "删除记录"]);
    expect(commands(opened)).toEqual([{ taskId: "a", action: "delete", deleteFiles: false }]);
  });

  test("询问期间下载完了：文件已经删不到，按现在的情况重新问", async () => {
    const opened = await openCloud({ remoteTasks: [remoteTask("a")] }, { pushWhileAsking: true });
    const asked = new Set<string>();
    let pushed = false;
    opened.app.onDialog(async ({ buttons }) => {
      asked.add(buttons.join());
      if (!buttons.includes("删除任务和文件")) return "删除记录";
      if (pushed) {
        // 推送送到时又问了一遍同一个框，由第一次来答。这一次等命令发出再答，不然会答到换上来的那个框。
        await opened.app.waitUntil(() => commands(opened).length > 0);
      } else {
        pushed = true;
        opened.core.push({ type: "remoteTasksChanged", data: [remoteTask("a", { status: "completed" })] });
        await opened.until("已完成");
      }
      return "删除任务和文件";
    });
    await removeTask(opened);
    expect([...asked]).toEqual(["取消,删除任务,删除任务和文件", "取消,删除记录"]);
    expect(commands(opened)).toEqual([{ taskId: "a", action: "delete", deleteFiles: false }]);
  });

  test("设备只在局域网里在线、没连上账号：不能暂停，写明原因", async () => {
    const opened = await openCloud({
      cloudDevices: [cloudDevice({ isOnline: false })],
      linkedDevices: [linked({ cloudDeviceId: "pc" })],
      remoteTasks: [remoteTask("a")],
    });
    await opened.app.press("id:remote-a");
    await opened.app.waitFor("id:remote-task-pause");
    expect(opened.app.enabled("id:remote-task-pause")).toBe(false);
    expect(opened.says("「办公室电脑」只在局域网里在线，没有连上账号，收不到命令。")).toBe(true);
  });

  test("任务多时另开一页；超长名称、无扩展名、未知大小都不显示假值", async () => {
    const odd = [
      remoteTask("long", { fileName: `${"很长的名字".repeat(60)}.iso` }),
      remoteTask("bare", { fileName: "README", totalBytes: null, downloadedBytes: 0, speed: 0, progress: 0 }),
      remoteTask("empty", { fileName: "", totalBytes: 0, downloadedBytes: 0, status: "completed" }),
    ];
    const many = Array.from({ length: 500 }, (_, index) => remoteTask(`t${index}`, { status: "completed" }));
    const opened = await openCloud({ remoteTasks: [...many, ...odd] });
    expect(opened.app.shows("id:remote-long") && opened.app.shows("id:remote-bare")).toBe(true);
    expect(opened.says("NaN") || opened.says("Infinity") || opened.says("null")).toBe(false);
    await opened.app.press("id:device-all-tasks");
    await opened.app.waitFor("id:remote-tasks");
    await opened.app.waitFor("id:remote-long");
  });

  test("面板里命令失败，原因写在面板里", async () => {
    const opened = await openCloud({ remoteTasks: [remoteTask("a")] });
    opened.fake.fail("agent.remote.command", new BridgeError("conflict", "offline", { reason: "targetDeviceOffline", retryable: true }));
    await opened.app.press("id:remote-a");
    await opened.app.waitFor("id:remote-task-pause");
    await opened.app.press("id:remote-task-pause");
    await opened.until("目标设备当前离线");
    expect(opened.app.shows("id:remote-task-sheet")).toBe(true);
  });

  // 失败的任务没有「重试」命令：重试就是重新下发。
  test("重试按原链接重新下发，再移除失败的记录", async () => {
    const opened = await openCloud({ remoteTasks: [remoteTask("a", { status: "failed", error: "x", saveDir: "D:\\iso" })] });
    await opened.app.press("role:button[重试 a.iso]");
    await opened.app.waitUntil(() => commands(opened).length === 1);
    expect(dispatched(opened)).toEqual([
      { toDevice: "pc", url: "https://files.example/a.iso", fileName: "a.iso", nameIsHint: true, saveDir: "D:\\iso" },
    ]);
    expect(commands(opened)).toEqual([{ taskId: "a", action: "delete", deleteFiles: false }]);
  });

  test("重试没有送达时保留失败的记录", async () => {
    const opened = await openCloud({ remoteTasks: [remoteTask("a", { status: "failed" })] });
    opened.fake.fail("agent.remote.dispatch", new BridgeError("conflict", "offline", { reason: "targetDeviceOffline", retryable: true }));
    await opened.app.press("role:button[重试 a.iso]");
    await opened.until("目标设备当前离线");
    expect(commands(opened)).toEqual([]);
  });
});

describe("下发", () => {
  test("账号设备离线：先说明上线后才开始，照常发送", async () => {
    const opened = await openCloud({ cloudDevices: [cloudDevice({ isOnline: false })] });
    await opened.app.press("id:device-dispatch");
    await opened.app.waitFor("id:dispatch-links");
    await opened.app.type("id:dispatch-links", "https://x.example/a.zip\nhttps://x.example/b.zip");
    await opened.app.press("id:dispatch-send");
    await opened.until("已向办公室电脑发送 2 个任务；该设备当前离线，上线后开始执行");
    expect(dispatched(opened).length).toBe(2);
  });

  test("只有直连的设备离线：不能下发，写明原因", async () => {
    const opened = await openPairing({ fixture, agent: { linkedDevices: [linked({ fingerprint: "7f3a91c2", online: false })] } });
    await opened.app.press("打开直连设备");
    await opened.app.waitFor("id:device-dispatch");
    expect(opened.app.enabled("id:device-dispatch")).toBe(false);
    expect(opened.says("离线，上线后再操作")).toBe(true);
  });

  test("没送达的链接留在输入里", async () => {
    const opened = await openCloud();
    opened.core.respond("agent.remote.dispatch", (params) => {
      const { url } = params as RemoteDispatchParams;
      if (url.endsWith("b.zip")) throw new BridgeError("invalidArgument", "dir", { reason: "saveDirUnavailable", retryable: false });
      return { task: remoteTask("new") };
    });
    await opened.app.press("id:device-dispatch");
    await opened.app.waitFor("id:dispatch-links");
    await opened.app.type("id:dispatch-links", "https://x.example/a.zip\nhttps://x.example/b.zip");
    await opened.app.press("id:dispatch-send");
    await opened.until("已发送 1 个，下面 1 个没有确认送达");
    await opened.app.press("id:dispatch-send");
    await opened.app.waitUntil(() => dispatched(opened).length === 3);
    expect(dispatched(opened).map(({ url }) => url.slice(-5))).toEqual(["a.zip", "b.zip", "b.zip"]);
  });
});

describe("下发面板关闭之后", () => {
  async function openDispatch(text: string): Promise<Opened> {
    const opened = await openCloud();
    await opened.app.press("id:device-dispatch");
    await opened.app.waitFor("id:dispatch-links");
    await opened.app.type("id:dispatch-links", text);
    return opened;
  }
  const links = (count: number) => Array.from({ length: count }, (_, index) => `https://x.example/${index}.zip`);
  const closed = ({ app }: Opened) => app.waitFor("id:dispatch-links", { state: "gone" });

  test("发送途中关闭：剩下的继续发完，再提示结果", async () => {
    const opened = await openDispatch(links(6).join("\n"));
    const release = opened.fake.hold("agent.remote.dispatch");
    await opened.app.press("id:dispatch-send");
    await opened.app.waitUntil(() => dispatched(opened).length === 1);
    await opened.app.back();
    await closed(opened);
    release();
    await opened.until("已向办公室电脑发送 6 个任务");
    expect(dispatched(opened).map(({ url }) => url)).toEqual(links(6));
  });

  test("关闭后有没送达的：写明数量，点「查看」找回", async () => {
    const opened = await openDispatch(links(3).join("\n"));
    opened.core.respond("agent.remote.dispatch", (params) => {
      if ((params as RemoteDispatchParams).url.endsWith("1.zip")) {
        throw new BridgeError("invalidArgument", "dir", { reason: "saveDirUnavailable", retryable: false });
      }
      return { task: remoteTask("new") };
    });
    const release = opened.fake.hold("agent.remote.dispatch");
    await opened.app.press("id:dispatch-send");
    await opened.app.back();
    await closed(opened);
    release();
    await opened.until("已发送 2 个，1 个没有确认送达");
    await opened.app.press("查看");
    await opened.app.waitFor("id:dispatch-links");
    expect(opened.app.value("id:dispatch-links")).toBe("https://x.example/1.zip");
  });

  test("填了还没发：关闭前先确认", async () => {
    const opened = await openDispatch(links(1).join("\n"));
    let keep = true;
    const titles: string[] = [];
    opened.app.onDialog((dialog) => {
      titles.push(dialog.title ?? "");
      return keep ? "继续编辑" : "放弃";
    });
    await opened.app.back();
    await opened.app.waitUntil(() => titles.length === 1);
    expect(titles[0]).toBe("放弃没保存的内容？");
    expect(opened.app.value("id:dispatch-links")).toBe("https://x.example/0.zip");
    keep = false;
    await opened.app.back();
    await closed(opened);
    expect(dispatched(opened)).toEqual([]);
  });

  test("失败后改写的行保留文件名；认不出的行留下并写明", async () => {
    const opened = await openDispatch("https://x.example/a?id=1\n  out=第一集.mkv\n这一行不是链接\nhttps://x.example/a?id=2\n  out=第二集.mkv");
    opened.fake.fail("agent.remote.dispatch", new BridgeError("invalidArgument", "dir", { reason: "saveDirUnavailable", retryable: false }), 2);
    await opened.app.press("id:dispatch-send");
    await opened.until("有 1 行认不出可以下发的链接");
    expect(opened.app.value("id:dispatch-links")).toContain("这一行不是链接");
    await opened.app.press("id:dispatch-send");
    await opened.app.waitUntil(() => dispatched(opened).length === 4);
    expect(dispatched(opened).map(({ fileName }) => fileName)).toEqual(["第一集.mkv", "第二集.mkv", "第一集.mkv", "第二集.mkv"]);
    await opened.app.waitUntil(() => opened.app.value("id:dispatch-links") === "这一行不是链接");
  });
});

describe("移除", () => {
  test("解除配对时写明主机也会移除，两边一起清掉", async () => {
    const opened = await openPairing({
      fixture,
      hosts: [{ id: "h1", name: "客厅主机", endpoint: "http://192.168.1.9:17800", linkFingerprint: "7f3a91c2" }],
      agent: { linkedDevices: [linked({ fingerprint: "7f3a91c2" })] },
    });
    const dialogs = answer(opened, "解除配对");
    await opened.app.press("打开直连设备");
    await opened.app.waitFor("id:device-unpair");
    await opened.app.press("id:device-unpair");
    await opened.app.waitUntil(() => opened.fake.argsOf("hosts.remove").length === 1);
    expect(dialogs[0]?.message).toContain("「客厅主机」也会从主机列表移除");
    expect(opened.fake.argsOf("agent.link.remove")).toEqual([{ fingerprint: "7f3a91c2" }]);
  });

  test("对方已解除、主机还保存着：删除记录前先说明主机会移除，取消则两样都留着", async () => {
    const opened = await openPairing({
      fixture,
      hosts: [{ id: "h1", name: "客厅主机", endpoint: "http://192.168.1.9:17800", linkFingerprint: "7f3a91c2" }],
      agent: { linkedDevices: [linked({ fingerprint: "7f3a91c2", revoked: true })] },
    });
    const dialogs = answer(opened, "取消");
    await opened.app.press("打开直连设备");
    await opened.app.press("role:button[删除记录]");
    await opened.app.waitUntil(() => dialogs.length === 1);
    expect(dialogs[0]?.message).toContain("「客厅主机」也会从主机列表移除");
    expect(opened.fake.argsOf("agent.link.remove")).toEqual([]);
    expect(opened.fake.argsOf("hosts.remove")).toEqual([]);
  });

  test("当前主机是别的机器时，失败原因里写的仍是本机", async () => {
    const opened = await openPairing({
      fixture,
      hosts: [{ id: "nas", name: "书房 NAS", endpoint: "192.168.1.20:17800", linkFingerprint: null }],
      currentId: "nas",
      agent: { linkedDevices: [linked({ fingerprint: "7f3a91c2" })] },
    });
    opened.fake.fail("agent.link.remove", new BridgeError("unavailable", "connection closed", { retryable: true }));
    answer(opened, "解除配对");
    await opened.app.press("打开直连设备");
    await opened.app.waitFor("id:device-unpair");
    await opened.app.press("id:device-unpair");
    await opened.until("与「本机」的连接中断");
  });

  test("解除配对迟到的结果不关掉后来打开的页", async () => {
    const opened = await openPairing({
      fixture,
      agent: { linkedDevices: [linked({ fingerprint: "7f3a91c2" })], cloudDevices: [cloudDevice()], cloudConnection: CONNECTED },
    });
    answer(opened, "解除配对");
    await opened.app.press("打开直连设备");
    await opened.app.waitFor("id:device-unpair");
    const release = opened.fake.hold("agent.link.remove");
    await opened.app.press("id:device-unpair");
    await opened.app.waitUntil(() => opened.fake.argsOf("agent.link.remove").length === 1);
    expect(opened.app.enabled("id:device-unpair")).toBe(false);
    await opened.app.back();
    await opened.app.press("打开云设备");
    await opened.app.waitFor("id:device-delete");
    release();
    await opened.app.wait(1000);
    expect(opened.app.shows("id:device-delete")).toBe(true);
  });

  test("删除云设备用记录 id，并写明局域网配对保留", async () => {
    const opened = await openCloud({ linkedDevices: [linked({ cloudDeviceId: "pc" })] });
    opened.core.respond("agent.device.delete", () => ({}));
    const dialogs = answer(opened, "删除设备");
    await opened.app.press("id:device-delete");
    await opened.app.waitUntil(() => opened.fake.argsOf("agent.device.delete").length === 1);
    expect(dialogs[0]?.message).toContain("局域网配对会保留");
    expect(opened.fake.argsOf("agent.device.delete")).toEqual([{ id: "row-pc" }]);
    expect(opened.fake.argsOf("agent.link.remove")).toEqual([]);
  });
});
