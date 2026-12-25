import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../bridge/error";
import { sampleCapture } from "../../bridge/fake/host";
import { sampleSelection } from "../../bridge/fake/samples";
import { openShell } from "./harness";

const title = (text: string) => `role:header[${text}]`;
const offline = new BridgeError("unavailable", "connection refused", { retryable: true });

describe("外部唤起", () => {
  test("open:先切到目标主机，再打开任务", async () => {
    const { app, fake } = await openShell();
    await app.host.send("open", { target: "task", hostId: "nas", taskId: "t-iso" });
    await app.waitUntil(() => app.shows(title("任务 t-iso")));
    expect(fake.argsOf("hosts.setCurrent")).toEqual([{ id: "nas" }]);
    await app.waitUntil(() => fake.sessions("local") === 0);
    expect(fake.sessions("nas")).toBe(1);
  });

  test("open:主机连不上时留在原处并说明原因", async () => {
    const { app, fake, says } = await openShell({
      before: (host) => host.fail("session.open:nas", offline, Number.POSITIVE_INFINITY),
    });
    await app.host.send("open", { target: "task", hostId: "nas", taskId: "t-iso" });
    await app.waitUntil(() => says("书房 NAS"));
    expect(app.shows(title("任务 t-iso"))).toBe(false);
    expect(fake.sessions("local")).toBe(1);
  });

  test("open:主机已被移除时说明", async () => {
    const { app, says } = await openShell();
    await app.host.send("open", { target: "task", hostId: "gone", taskId: "t-iso" });
    await app.waitUntil(() => says("这台主机已经移除"));
    expect(app.shows(title("任务 t-iso"))).toBe(false);
  });

  test("capture:提交与放弃各回报一次，退场之后才回报", async () => {
    const { app, fake } = await openShell();
    await app.host.send("capture", sampleCapture({ id: "c1" }));
    await app.waitUntil(() => app.shows("text:https://files.example.com/archive.zip"));
    expect(fake.argsOf("capture.done")).toEqual([]);
    await app.press("提交");
    await app.waitUntil(() => fake.argsOf("capture.done").length === 1);

    await app.host.send("capture", sampleCapture({ id: "c2" }));
    await app.waitUntil(() => app.shows(title("新建面板")));
    await app.back();
    await app.waitUntil(() => fake.argsOf("capture.done").length === 2);
    expect(fake.argsOf("capture.done")).toEqual([
      { id: "c1", result: "created" },
      { id: "c2", result: "dismissed" },
    ]);
  });

  test("capture:已有面板时先收起它，再显示唤起的内容", async () => {
    const { app } = await openShell();
    await app.press("连开两个面板");
    await app.waitUntil(() => app.shows("没有链接"));
    await app.host.send("capture", sampleCapture({ id: "c1" }));
    await app.waitUntil(() => !app.shows("没有链接"));
  });

  test("网页触发的下载等已打开的面板关闭后才出现，关闭后回报并打开下一个", async () => {
    const { app, fake } = await openShell({ open: { clock: {} } });
    await app.press("打开网页");
    await app.press("填写时网页触发下载");
    await app.waitUntil(() => app.shows("没有链接"));
    await app.clock!.runFor(1000);
    expect(app.shows("没有链接")).toBe(true);
    await app.press("提交");
    await app.waitUntil(() => app.shows("text:https://web.example.com/w1"));
    expect(fake.argsOf("capture.done")).toEqual([]);
    await app.press("提交");
    await app.waitUntil(() => app.shows("text:https://web.example.com/w2"));
    expect(fake.argsOf("capture.done")).toEqual([{ id: "w1", result: "created" }]);
    await app.back();
    await app.waitUntil(() => fake.argsOf("capture.done").length === 2);
    expect(fake.argsOf("capture.done")[1]).toEqual({ id: "w2", result: "dismissed" });
  });

  test("外部唤起排在等待中的网页下载之前", async () => {
    const { app } = await openShell({ open: { clock: {} } });
    await app.press("打开网页");
    await app.press("填写时网页触发下载");
    await app.waitUntil(() => app.shows("没有链接"));
    await app.host.send("capture", sampleCapture({ id: "c1" }));
    await app.waitUntil(() => app.shows("text:https://files.example.com/archive.zip"));
    await app.press("提交");
    await app.waitUntil(() => app.shows("text:https://web.example.com/w1"));
  });

  test("通知指向的选择排在等待中的网页下载之前", async () => {
    const { app, fake } = await openShell({ open: { clock: {} } });
    await app.press("打开网页");
    await app.press("填写时网页触发下载");
    await app.waitUntil(() => app.shows("没有链接"));
    fake.core().daemon({ type: "selectionPending", data: sampleSelection("甲") });
    await app.host.send("open", { target: "selection", hostId: "local", requestId: "sel-甲" });
    await app.waitUntil(() => app.shows(title("画质 甲")));
    await app.press("选第一项");
    await app.waitUntil(() => app.shows("text:https://web.example.com/w1"));
  });

  test("确认窗只有新建面板，没有导航", async () => {
    const { app } = await openShell({ params: { surface: "capture" } });
    expect(app.shows("role:tab[下载]")).toBe(false);
    await app.host.send("capture", sampleCapture({ id: "c1" }));
    await app.waitUntil(() => app.shows(title("新建面板")));
    expect(app.shows("role:tab[下载]")).toBe(false);
  });

  test("免打扰下载的提示能直接打开任务", async () => {
    const { app } = await openShell();
    await app.host.send("capture.settled", { result: "created", hostId: "local", taskId: "t-iso", target: null });
    await app.press("查看");
    await app.waitUntil(() => app.shows(title("任务 t-iso")));
  });

  test("接连开始的下载并成一条，「查看」回到被网页盖住的列表", async () => {
    const { app, says } = await openShell();
    await app.press("打开网页");
    await app.waitUntil(() => app.shows("第一个网页"));
    for (const taskId of ["t1", "t2", "t3"]) {
      await app.host.send("capture.settled", { result: "created", hostId: "local", taskId, target: null });
    }
    expect(says("已开始 3 个下载")).toBe(true);
    await app.press("查看");
    await app.waitUntil(() => app.shows(title("下载页")) && !app.shows("第一个网页"));
  });

  test("提示收起后再开始的下载重新计数", async () => {
    const { app, says } = await openShell({ open: { clock: {} } });
    const created = (taskId: string) =>
      app.host.send("capture.settled", { result: "created", hostId: "local", taskId, target: null });
    await created("t1");
    await app.clock!.runFor(2000);
    await created("t2");
    // 合并会重新计时，从第一条算起已经超过 3 秒。
    await app.clock!.runFor(2000);
    expect(says("已开始 2 个下载")).toBe(true);
    await app.clock!.runFor(3500);
    await created("t3");
    expect(says("已开始下载")).toBe(true);
  });

  test("有一个没确认送达时，提醒不被发往同一台设备的下一个成功换掉", async () => {
    const { app, says } = await openShell();
    const sent = (result: string, target: string) =>
      app.host.send("capture.settled", { result, hostId: "local", taskId: null, target });
    await sent("sent", "link:a");
    expect(says("无法确认投递结果")).toBe(false);
    await sent("uncertain", "link:a");
    await sent("sent", "link:a");
    expect(says("无法确认投递结果")).toBe(true);
    await sent("sent", "link:b");
    expect(says("无法确认投递结果")).toBe(false);
  });

  test("完成提示：平板的列表被网页盖住时照样提示", async () => {
    const { app, says } = await openShell({ open: { width: 1024, height: 768 } });
    const completed = (fileName: string) =>
      app.host.send("notify.completed", { hostId: "local", taskId: "t9", fileName });
    await app.press("打开任务");
    await completed("a.iso");
    expect(says("a.iso")).toBe(false);
    await app.press("打开网页");
    await completed("b.iso");
    expect(says("b.iso")).toBe(true);
  });

  test("完成提示：正看着这个任务的详情时不重复提示，不论从哪个标签打开", async () => {
    const { app, says } = await openShell();
    await app.host.send("open", { target: "update" });
    await app.press("说明网页");
    await app.press("查看任务");
    await app.waitUntil(() => app.shows(title("任务 t2")));
    await app.host.send("notify.completed", { hostId: "local", taskId: "t2", fileName: "a.iso" });
    expect(says("a.iso")).toBe(false);
    await app.host.send("notify.completed", { hostId: "local", taskId: "t9", fileName: "b.iso" });
    expect(says("b.iso")).toBe(true);
  });

  test("open:选择请求晚于通知到达也能打开，并且先于其他请求", async () => {
    const { app, fake, says } = await openShell({ open: { clock: {} } });
    await app.host.send("open", { target: "selection", hostId: "local", requestId: "sel-乙" });
    fake.core().daemon(
      { type: "selectionPending", data: sampleSelection("甲") },
      { type: "selectionPending", data: sampleSelection("乙") },
    );
    await app.waitUntil(() => app.shows(title("画质 乙")));
    await app.clock!.runFor(4000);
    expect(app.shows(title("画质 乙"))).toBe(true);
    expect(says("已经处理")).toBe(false);
  });

  test("open:重连途中点选择通知，连上之前不说已经处理完，连上后直接显示", async () => {
    const { app, fake, says } = await openShell({ open: { clock: {} } });
    fake.core().disconnect();
    await app.host.send("open", { target: "selection", hostId: "local", requestId: "sel-甲" });
    await app.clock!.runFor(5000);
    expect(says("已经处理")).toBe(false);
    fake.core().reconnect();
    fake.core().daemon({ type: "selectionPending", data: sampleSelection("甲") });
    await app.waitUntil(() => app.shows(title("画质 甲")));
    await app.clock!.runFor(4000);
    expect(says("已经处理")).toBe(false);
  });

  test("open:选择请求已经处理完时说明", async () => {
    const { app, says } = await openShell({ open: { clock: {} } });
    await app.host.send("open", { target: "selection", hostId: "local", requestId: "sel-甲" });
    await app.clock!.runFor(3500);
    expect(says("已经处理")).toBe(true);
  });

  test("完成提示：列表正显示这台主机时不重复提示", async () => {
    const { app, says } = await openShell();
    await app.host.send("notify.completed", { hostId: "local", taskId: "t9", fileName: "a.iso" });
    expect(says("a.iso")).toBe(false);
    await app.host.send("notify.completed", { hostId: "nas", taskId: "t9", fileName: "b.iso" });
    expect(says("b.iso")).toBe(true);
  });

  test("提示不盖住页面底部的操作区", async () => {
    const { app } = await openShell();
    await app.press("打开任务");
    await app.waitUntil(() => app.shows("打开文件"));
    await app.press("打开文件");
    await app.waitUntil(() => app.shows("没有能打开它的应用"));
    const message = app.layout("text:没有能打开它的应用")!;
    const button = app.layout("role:button[打开文件]")!;
    expect(message.y + message.height).toBeLessThanOrEqual(button.y);
  });

  test("提示 3 秒后消失，面板打开期间不出现", async () => {
    const { app, says } = await openShell({ open: { clock: {} } });
    await app.press("role:tab[设置]");
    await app.press("role:button[新建下载]");
    await app.clock!.runFor(1000);
    await app.host.send("notify.completed", { hostId: "local", taskId: "t9", fileName: "a.iso" });
    expect(says("a.iso")).toBe(false);
    await app.back();
    await app.clock!.runFor(1000);
    expect(says("a.iso")).toBe(true);
    await app.clock!.runFor(3500);
    expect(says("a.iso")).toBe(false);
  });
});

describe("连接状态", () => {
  test("连不上时给出原因，重试成功后横幅消失", async () => {
    const { app, fake, says } = await openShell({
      currentId: "nas",
      before: (host) => host.fail("session.open:nas", offline, Number.POSITIVE_INFINITY),
    });
    await app.waitUntil(() => says("无法连接「书房 NAS」"));
    expect(says("connection refused")).toBe(false);
    fake.heal("session.open:nas");
    await app.press("重试");
    await app.waitUntil(() => !says("无法连接「书房 NAS」"));
  });

  test("版本不同：确认后更新主机，重启连上后恢复", async () => {
    const { app, fake, says } = await openShell({
      currentId: "nas",
      open: { clock: {} },
      before: (host) => host.updates.mismatch("nas", { hostVersion: "0.8.0", hostIsNewer: false }),
    });
    await app.waitUntil(() => says("0.8.0"));
    app.onDialog(() => "更新主机");
    await app.press("更新主机");
    await app.waitUntil(() => says("正在更新「书房 NAS」"));
    expect(fake.argsOf("hostUpdate.install")).toHaveLength(1);

    fake.updates.mismatch("nas", null);
    fake.updates.restart("nas");
    await app.waitUntil(() => says("正在重启"));
    await app.clock!.runFor(3500);
    await app.waitUntil(() => !says("正在重启") && !says("0.8.0"));
    expect(fake.sessions("nas")).toBe(1);
  });

  test("版本不同：不确认就不更新", async () => {
    const { app, fake, says } = await openShell({
      currentId: "nas",
      before: (host) => host.updates.mismatch("nas", { hostVersion: "0.8.0", hostIsNewer: false }),
    });
    await app.waitUntil(() => says("0.8.0"));
    app.onDialog(() => "取消");
    await app.press("更新主机");
    expect(fake.argsOf("hostUpdate.install")).toHaveLength(0);
  });
});

test("语言改变时，导航与组件自带文字原地更新", async () => {
  const { app, fake } = await openShell();
  await app.type("label:备注", "晚上再下");
  fake.emit("prefs.changed", { values: { ...fake.params.prefs, "mobile.locale": "en" } });
  await app.waitUntil(() => app.shows("role:tab[Downloads]"));
  expect(app.value("label:备注")).toBe("晚上再下");
  await app.press("连开两个面板");
  await app.waitUntil(() => app.shows("role:button[Close]"));
});
