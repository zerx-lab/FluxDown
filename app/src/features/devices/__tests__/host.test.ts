import { describe, expect, test } from "nsh/test";
import { BridgeError, type HostCalls } from "../../../bridge";
import type { FakeHost } from "../../../bridge/fake/host";
import { CAPABILITY_AGENT_GATEWAY } from "../../../shared/protocol";
import type { Shell } from "../../../shell/__tests__/harness";
import { answer, KEY, openDevices, type OpenOptions, setAgent } from "./harness";

const OFFLINE = new BridgeError("unavailable", "connect ECONNREFUSED", { retryable: true });
const TIMEOUT = new BridgeError("timeout", "connect timed out", { retryable: true });
const REFUSED = new BridgeError("unauthorized", "access key rejected (HTTP 401)");

const changes = (fake: FakeHost) => fake.argsOf<HostCalls["hosts.update"]["args"]>("hosts.update");
const block = ({ app }: Shell, id: string) => app.texts(`id:${id}`).join("");

async function openHost(button: string, options?: OpenOptions): Promise<Shell> {
  const shell = await openDevices(options);
  await shell.app.press(button);
  await shell.app.waitFor("id:host-status");
  return shell;
}

describe("主机页", () => {
  test("连着时写出地址、连接方式、延迟、剩余空间，以及它有哪些功能", async () => {
    const shell = await openHost("打开 NAS", {
      before: (fake) => {
        const core = fake.core("nas");
        Object.assign(core.hello, { capabilities: [CAPABILITY_AGENT_GATEWAY] });
        const { daemon } = core.snapshot;
        setAgent(core, { daemon: { ...daemon, runtimeStats: { ...daemon.runtimeStats, diskFreeBytes: 5 * 1024 ** 3 } } });
      },
    });
    await shell.app.waitUntil(() => block(shell, "host-connection").includes(" ms"));
    expect(block(shell, "host-status")).toContain("已连接");
    const info = block(shell, "host-connection");
    expect(info).toContain("192.168.1.20:17800");
    expect(info).toContain("访问密钥");
    expect(info).toContain("5.0\u00a0GB");
    expect(block(shell, "host-features")).toContain("API 服务可以使用");
    expect(block(shell, "host-features")).toContain("云同步这台主机没有");
  });

  test("离线：说明怎样排查，重试后接着可用", async () => {
    const shell = await openHost("打开 NAS", { before: (fake) => fake.fail("session.open:nas", OFFLINE, Infinity) });
    const { app, fake, until } = shell;
    await until("无法连接「书房 NAS」");
    await until("请确认主机已开机");
    expect(app.shows("id:host-switch")).toBe(false);
    fake.heal("session.open:nas");
    await app.press("role:button[重试]");
    await app.waitUntil(() => block(shell, "host-status").includes("已连接"));
    expect(shell.says("无法连接「书房 NAS」")).toBe(false);
  });

  test("当前主机重连中：保留信息，不给出要主机应答的动作", async () => {
    const shell = await openHost("打开 NAS", { currentId: "nas" });
    const { app, fake } = shell;
    await app.waitFor("id:host-update-check");
    fake.core("nas").disconnect();
    await app.waitUntil(() => block(shell, "host-status").includes("正在重连…"));
    expect(app.shows("id:host-update-check")).toBe(false);
    expect(block(shell, "host-update")).toContain("v0.9.0");
  });

  test("只在看得见时连着并测延迟：退到后台、离开都断开（#1120）", async () => {
    const { app, fake } = await openHost("打开 NAS");
    const pings = () => fake.argsOf<unknown>("system.ping").length;
    await app.waitUntil(() => pings() > 0);
    expect(fake.sessions("nas")).toBe(1);
    fake.emit("lifecycle", { visible: false });
    await app.waitUntil(() => fake.sessions("nas") === 0);
    const before = pings();
    await app.clock?.runFor(60_000);
    expect(pings()).toBe(before);

    fake.emit("lifecycle", { visible: true });
    await app.waitUntil(() => fake.sessions("nas") === 1);
    await app.back();
    await app.waitFor("id:device-host:nas");
    await app.waitUntil(() => fake.sessions("nas") === 0);
  });

  test("切换到这台主机；连不上时原因写在按钮下", async () => {
    const { app, fake, until } = await openHost("打开 NAS");
    await app.waitFor("id:host-switch");
    fake.fail("session.open", OFFLINE);
    await app.press("id:host-switch");
    await until("无法连接到 FluxDown 服务。");
    await app.press("id:host-switch");
    await until("当前主机");
    expect(fake.argsOf("hosts.setCurrent")).toEqual([{ id: "nas" }]);
    expect(app.shows("id:host-switch")).toBe(false);
  });

  test("别处已经把它移除：说明并能返回", async () => {
    const { app, fake, until } = await openHost("打开 NAS");
    fake.emit("hosts.changed", { hosts: [], currentId: "local" });
    await until("这台主机已经移除");
    // 标题栏里也有一个「返回」。
    await app.press("role:button[返回] >> nth=1");
    await app.waitFor("id:devices-hosts");
  });
});

/** 在主机页打开修改面板，把地址换成 `address`。 */
async function enterAddress({ app }: Shell, address: string): Promise<void> {
  await app.press("id:host-edit");
  await app.waitFor("id:edit-host-address");
  await app.clear("id:edit-host-address");
  await app.type("id:edit-host-address", address);
}

/** 换成 192.168.1.99 与新密钥，不等结果就关掉面板。返回的函数让这次保存有结果；`failure` 是没改成的原因。 */
async function saveAndClose(shell: Shell, failure?: BridgeError): Promise<() => void> {
  const { app, fake } = shell;
  await enterAddress(shell, "192.168.1.99");
  await app.type("id:edit-host-key", KEY);
  if (failure !== undefined) fake.fail("hosts.update", failure);
  const release = fake.hold("hosts.update");
  await app.press("id:edit-host-save");
  await app.back();
  await app.waitFor("id:edit-host-sheet", { state: "gone" });
  return release;
}

describe("修改地址与密钥", () => {
  test("等待时关掉面板：没改成就提示主机名与原因，重新编辑带回地址，密钥要重填", async () => {
    const shell = await openHost("打开 NAS");
    const { app, fake, until } = shell;
    const release = await saveAndClose(shell, TIMEOUT);
    release();
    await until("「书房 NAS」没有修改成功。连接超时，请检查地址以及主机是否在线。");
    expect(block(shell, "host-connection")).toContain("192.168.1.20:17800");
    await app.press("role:button[重新编辑]");
    await app.waitFor("id:edit-host-address");
    expect(app.value("id:edit-host-address")).toBe("192.168.1.99");
    expect(app.value("id:edit-host-key")).toBe("");
    expect(block(shell, "edit-host-sheet")).toContain("要更换请重新填写");
    const seen = [...app.texts(), JSON.stringify([fake.argsOf("prefs.set"), fake.argsOf("log.write")])];
    expect(seen.some((text) => text.includes(KEY))).toBe(false);

    await app.press("id:edit-host-save");
    await app.waitFor("id:edit-host-sheet", { state: "gone" });
    expect(changes(fake)[1]).toEqual({ id: "nas", endpoint: "http://192.168.1.99:17800", verify: true });
  });

  test("等待时关掉面板：改成了也说一声", async () => {
    const shell = await openHost("打开 NAS");
    const release = await saveAndClose(shell);
    release();
    await shell.until("已保存「书房 NAS」的新设置");
    expect(block(shell, "host-connection")).toContain("192.168.1.99:17800");
  });

  test("等待时关掉又打开：还是同一次保存，没改成就写在面板里，不另外提示", async () => {
    const shell = await openHost("打开 NAS");
    const { app, fake, until } = shell;
    const release = await saveAndClose(shell, TIMEOUT);
    await app.press("id:host-edit");
    await app.waitFor("id:edit-host-address");
    expect(app.value("id:edit-host-address")).toBe("192.168.1.99");
    expect(app.enabled("id:edit-host-save")).toBe(false);
    release();
    await until("原来的设置没有改动。");
    expect(app.enabled("id:edit-host-save")).toBe(true);
    app.onDialog(() => "放弃");
    await app.back();
    await app.waitFor("id:edit-host-sheet", { state: "gone" });
    await app.wait(500);
    expect(shell.says("没有修改成功")).toBe(false);
    expect(changes(fake)).toHaveLength(1);
  });

  test("等待时关掉又打开再改：最后写下的是后填的地址", async () => {
    const shell = await openHost("打开 NAS");
    const { app, fake } = shell;
    const release = await saveAndClose(shell);
    await enterAddress(shell, "192.168.1.21");
    await app.press("id:edit-host-save");
    expect(changes(fake)).toHaveLength(1);
    release();
    await app.waitFor("id:edit-host-sheet", { state: "gone" });
    expect(changes(fake).map(({ endpoint }) => endpoint)).toEqual(["http://192.168.1.99:17800", "http://192.168.1.21:17800"]);
    expect(block(shell, "host-connection")).toContain("192.168.1.21:17800");
  });

  test("等待时关掉又打开，改过却没保存就关掉：前一次没改成仍会提示", async () => {
    const shell = await openHost("打开 NAS");
    const { app, until } = shell;
    const release = await saveAndClose(shell, TIMEOUT);
    await enterAddress(shell, "192.168.1.21");
    app.onDialog(() => "放弃");
    await app.back();
    await app.waitFor("id:edit-host-sheet", { state: "gone" });
    release();
    await until("「书房 NAS」没有修改成功。");
    await app.press("role:button[重新编辑]");
    await app.waitFor("id:edit-host-address");
    expect(app.value("id:edit-host-address")).toBe("192.168.1.99");
  });

  test("没改成的提示还在时又去改成了：提示换成已保存", async () => {
    const shell = await openHost("打开 NAS");
    const { app, until, says } = shell;
    const release = await saveAndClose(shell, TIMEOUT);
    release();
    await until("没有修改成功");
    await enterAddress(shell, "192.168.1.21");
    await app.press("id:edit-host-save");
    await app.waitFor("id:edit-host-sheet", { state: "gone" });
    await until("已保存「书房 NAS」的新设置");
    expect(says("没有修改成功")).toBe(false);
    expect(block(shell, "host-connection")).toContain("192.168.1.21:17800");
  });

  test("关掉面板后主机被移除：不再提示没有修改成功", async () => {
    const shell = await openHost("打开 NAS");
    const { app, fake, until, says } = shell;
    const release = await saveAndClose(shell, TIMEOUT);
    fake.emit("hosts.changed", { hosts: [], currentId: "local" });
    await until("这台主机已经移除");
    release();
    await app.wait(500);
    expect(says("没有修改成功")).toBe(false);
  });

  test("新地址连不上：原来的设置不动；可以选择不连接直接保存", async () => {
    const shell = await openHost("打开 NAS");
    const { app, fake, until } = shell;
    await enterAddress(shell, "192.168.1.99");
    fake.fail("hosts.update", OFFLINE);
    await app.press("id:edit-host-save");
    await until("原来的设置没有改动。");
    expect(changes(fake)).toEqual([{ id: "nas", endpoint: "http://192.168.1.99:17800", verify: true }]);
    expect(block(shell, "host-connection")).toContain("192.168.1.20:17800");

    await app.press("不连接，直接保存");
    await app.waitFor("id:edit-host-sheet", { state: "gone" });
    expect(changes(fake)[1]).toEqual({ id: "nas", endpoint: "http://192.168.1.99:17800" });
    expect(block(shell, "host-connection")).toContain("192.168.1.99:17800");
    // 面板里已经说过的失败，关掉后不再提示一遍。
    expect(shell.says("没有修改成功")).toBe(false);
  });

  test("密钥失效：换上新密钥后重新连接；密钥不出现在界面和日志里", async () => {
    const shell = await openHost("打开 NAS", { before: (fake) => fake.fail("session.open:nas", REFUSED, Infinity) });
    const { app, fake, until } = shell;
    await until("可能已在主机上改过");
    await app.press("role:button[输入新密钥]");
    await app.type("id:edit-host-key", KEY);
    fake.fail("hosts.update", REFUSED);
    await app.press("id:edit-host-save");
    await until("访问密钥无效，请检查后重试。");
    const seen = () => [...app.texts(), JSON.stringify([fake.argsOf("prefs.set"), fake.argsOf("log.write")])];
    expect(seen().some((text) => text.includes(KEY))).toBe(false);

    fake.heal("session.open:nas");
    await app.press("id:edit-host-save");
    await app.waitFor("id:edit-host-sheet", { state: "gone" });
    await app.waitUntil(() => block(shell, "host-status").includes("已连接"));
    expect(changes(fake)[1]?.accessKey).toBe(KEY);
  });

  test("没有改动时不能保存；配对添加的主机没有密钥可改", async () => {
    const { app, until } = await openHost("打开工作站");
    await app.press("id:host-edit");
    await until("这台主机是配对添加的，没有访问密钥可改。");
    expect(app.shows("id:edit-host-key")).toBe(false);
    expect(app.enabled("id:edit-host-save")).toBe(false);
  });

  test("配对被对方撤销：带着对方的身份去重新配对", async () => {
    const { app, until } = await openHost("打开工作站", { before: (fake) => fake.fail("session.open:desk", REFUSED, Infinity) });
    await until("这台设备不能再管理它");
    await app.press("role:button[重新配对]");
    await app.waitFor("id:pairing-code");
  });
});

describe("改名与移除", () => {
  test("改名：空名不能保存", async () => {
    const { app, fake } = await openHost("打开 NAS");
    await app.press("id:host-rename");
    await app.waitFor("id:host-rename-name");
    await app.clear("id:host-rename-name");
    expect(app.enabled("id:host-rename-save")).toBe(false);
    await app.type("id:host-rename-name", " 客厅 NAS ");
    await app.press("id:host-rename-save");
    await app.waitFor("role:header[客厅 NAS]");
    expect(changes(fake)).toEqual([{ id: "nas", name: "客厅 NAS" }]);
  });

  test("改名没保存就返回：先问，继续编辑时输入还在", async () => {
    const { app } = await openHost("打开 NAS");
    await app.press("id:host-rename");
    await app.waitFor("id:host-rename-name");
    await app.clear("id:host-rename-name");
    await app.type("id:host-rename-name", "客厅");
    const titles: string[] = [];
    app.onDialog((dialog) => {
      titles.push(dialog.title ?? "");
      return "继续编辑";
    });
    await app.back();
    await app.waitUntil(() => titles.length === 1);
    expect(titles[0]).toBe("放弃没保存的内容？");
    expect(app.value("id:host-rename-name")).toBe("客厅");
  });

  test("移除前写明后果；取消就什么都不做", async () => {
    const shell = await openHost("打开 NAS", { currentId: "nas" });
    const { app, fake, until } = shell;
    const dialogs = answer(shell, "取消");
    await app.press("id:host-remove");
    expect(dialogs[0]?.title).toBe("移除「书房 NAS」？");
    expect(dialogs[0]?.message).toContain("主机上的任务不受影响");
    expect(dialogs[0]?.message).toContain("之后会切换回「本机」。");
    expect(fake.argsOf("hosts.remove")).toEqual([]);

    answer(shell, "移除主机");
    await app.press("id:host-remove");
    await until("已移除「书房 NAS」");
    await app.waitFor("id:devices-hosts");
    expect(app.shows("id:device-host:nas")).toBe(false);
    await app.waitUntil(() => block(shell, "device-host:local").includes("当前主机"));
  });

  test("移除途中去了别的页面：不把那一页关掉", async () => {
    const shell = await openHost("打开 NAS");
    const { app, fake, until } = shell;
    answer(shell, "移除主机");
    const release = fake.hold("hosts.remove");
    await app.press("id:host-remove");
    await app.back();
    await app.press("id:device-host:desk");
    await app.waitFor("role:header[工作站]");
    release();
    await until("已移除「书房 NAS」");
    expect(app.shows("role:header[工作站]")).toBe(true);
  });

  test("移除配对的主机时写明会解除配对", async () => {
    const shell = await openHost("打开工作站");
    const dialogs = answer(shell, "取消");
    await shell.app.press("id:host-remove");
    expect(dialogs[0]?.message).toContain("解除与它的配对");
  });

  test("没能移除：说明原因，主机还在", async () => {
    const shell = await openHost("打开 NAS");
    answer(shell, "移除主机");
    shell.fake.fail("hosts.remove", new BridgeError("ioError", "disk is full"));
    await shell.app.press("id:host-remove");
    await shell.app.waitFor("id:host-status");
    expect(shell.app.enabled("id:host-remove")).toBe(true);
    expect(shell.says("已移除")).toBe(false);
  });
});
