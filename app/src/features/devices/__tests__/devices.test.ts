import { describe, expect, test } from "nsh/test";
import { BridgeError, SAMPLE_HOSTS } from "../../../bridge";
import type { Shell } from "../../../shell/__tests__/harness";
import { device, signedIn } from "../../account/__tests__/harness";
import { CONNECTED, linked } from "../../pairing/__tests__/harness";
import { openDevices, type OpenOptions, opens, setAgent, setUpdate } from "./harness";

const row = ({ app }: Shell, id: string) => app.texts(`id:${id}`).join("");

async function openPage(options?: OpenOptions): Promise<Shell> {
  const shell = await openDevices(options);
  await shell.app.press("role:tab[设备]");
  await shell.app.waitFor("id:device-host:local");
  return shell;
}

describe("设备首页", () => {
  test("每台机器只出现一次：已保存为主机的设备不再列进「可下发」", async () => {
    const shell = await openPage({
      before: (fake) => {
        setAgent(fake.core(), {
          session: signedIn(),
          cloudConnection: CONNECTED,
          cloudDevices: [device("手机", { isCurrent: true }), device("办公室电脑"), device("NAS 的账号名", { deviceId: "dev-nas" })],
          // 「工作站」就是经这份配对保存的主机。
          linkedDevices: [linked({ fingerprint: "b04e77d1", name: "工作站的配对名" }), linked()],
        });
        setAgent(fake.core("nas"), { session: signedIn({ device: device("nas") }) });
      },
    });
    // 「书房 NAS」是账号里的哪台设备，连上它才知道。
    await shell.app.waitFor("text:NAS 的账号名", { state: "gone" });
    const sendTo = row(shell, "devices-dispatch");
    expect(sendTo).toContain("办公室电脑");
    expect(sendTo).toContain("卧室电脑");
    expect(sendTo).not.toContain("工作站");
    expect(sendTo).not.toContain("手机");
    expect(row(shell, "devices-hosts")).toContain("书房 NAS");
  });

  test("主机关机后仍认得出它是账号里的哪台设备", async () => {
    const shell = await openPage({
      prefs: { "ui.hosts.info": JSON.stringify({ nas: { version: "0.8.5", latest: null, deviceId: "dev-nas" } }) },
      before: (fake) => {
        setAgent(fake.core(), { session: signedIn(), cloudConnection: CONNECTED, cloudDevices: [device("NAS 的账号名", { deviceId: "dev-nas" })] });
        fake.fail("session.open:nas", new BridgeError("unavailable", "connect timed out"), Infinity);
      },
    });
    await shell.app.waitUntil(() => row(shell, "device-host:nas").includes("离线 · v0.8.5"));
    expect(row(shell, "devices-dispatch")).not.toContain("NAS 的账号名");
  });

  test("行内写明状态、版本与可用的更新；离线、密钥失效、版本不同各有说法", async () => {
    const shell = await openPage({
      hosts: [
        ...SAMPLE_HOSTS,
        { id: "key", name: "旧笔记本", endpoint: "192.168.1.40:17800", linkFingerprint: null },
        { id: "old", name: "树莓派", endpoint: "192.168.1.41:17800", linkFingerprint: null },
      ],
      before: (fake) => {
        setUpdate(fake.core("nas"), { phase: "available", hasUpdate: true, latestVersion: "0.10.0" });
        fake.fail("session.open:key", new BridgeError("unauthorized", "access key rejected"), Infinity);
        fake.updates.mismatch("old", { hostVersion: "0.8.0", hostIsNewer: false });
      },
    });
    await shell.app.waitUntil(() => row(shell, "device-host:old").includes("版本不同 · v0.8.0"));
    expect(row(shell, "device-host:local")).toContain("当前主机");
    expect(row(shell, "devices-hosts")).toContain("书房 NAS在线 · v0.9.0v0.10.0");
    expect(row(shell, "device-host:desk")).toContain("离线");
    expect(row(shell, "device-host:key")).toContain("访问密钥已失效");
  });

  test("看过一次就断开，离开这一页后不再连接任何主机（#1120）", async () => {
    const { app, fake } = await openPage();
    await app.waitUntil(() => opens(fake, "nas") === 1 && fake.sessions("nas") === 0);
    await app.press("role:tab[下载]");
    await app.clock?.runFor(600_000);
    expect(opens(fake, "nas")).toBe(1);
    expect(opens(fake, "desk")).toBe(1);
  });

  test("下拉刷新重新连接每台主机，并重新取配对设备的在线状态", async () => {
    const { app, fake } = await openPage();
    await app.waitUntil(() => opens(fake, "nas") === 1 && fake.sessions("nas") === 0);
    await app.drag("id:devices-hosts", { y: 400 });
    await app.waitUntil(() => opens(fake, "nas") === 2);
    expect(fake.argsOf<unknown>("agent.link.refresh").length).toBe(1);
  });

  for (const currentId of ["local", "nas"]) {
    test(`内置引擎没有启动（当前主机 ${currentId}）：说明原因并能重试，不当成主机关机`, async () => {
      const shell = await openDevices({
        currentId,
        before: (fake) => fake.fail("session.open:local", new BridgeError("unavailable", "engine did not start"), Infinity),
      });
      const { app, fake, until, says } = shell;
      await app.press("role:tab[设备]");
      await until("读不到设备名单");
      expect(row(shell, "device-host:local")).toContain("连接失败");
      expect(says("登录同一账号")).toBe(false);

      await app.press("id:device-host:local");
      await until("下载引擎没有启动");
      expect(says("请确认主机已开机")).toBe(false);
      expect(app.shows("role:button[修改地址]")).toBe(false);

      fake.heal("session.open:local");
      await app.press("role:button[重试]");
      await app.waitUntil(() => !says("下载引擎没有启动"));
      await app.back();
      await app.waitFor("id:device:link:7f3a91c2");
    });
  }

  test("没有保存主机、没有登录、没有配对：说明怎样开始", async () => {
    const { app, until } = await openPage({ hosts: [], before: (fake) => setAgent(fake.core(), { linkedDevices: [] }) });
    await until("添加电脑或 NAS 后，可以在这里管理它的下载。");
    await app.waitFor("id:devices-sign-in");
  });

  test("局域网权限被拒：连不上时说明原因，并能打开系统设置（#143）", async () => {
    const { app, fake, until } = await openPage({
      before: (host) => {
        host.handlers["permission.status"] = async () => ({ state: "denied" });
      },
    });
    await until("没有局域网权限");
    await app.press("打开系统设置");
    expect(fake.argsOf("system.openSettings")).toEqual([{ page: "app" }]);
  });
});

describe("切换主机", () => {
  const sheet = "role:header[切换主机]";

  test("失败原因写在那一行，面板留着；换成功才关闭", async () => {
    const shell = await openDevices();
    const { app, fake } = shell;
    await app.press("打开切换");
    await app.press("id:host-choice:desk");
    await app.waitUntil(() => row(shell, "host-choice:desk").includes("无法连接到 FluxDown 服务。"));
    expect(app.shows(sheet)).toBe(true);
    expect(fake.argsOf("hosts.setCurrent")).toEqual([]);

    await app.press("id:host-choice:nas");
    await app.waitFor(sheet, { state: "gone" });
    expect(fake.argsOf("hosts.setCurrent")).toEqual([{ id: "nas" }]);
  });

  test("切换途中写在那一行", async () => {
    const shell = await openDevices();
    const { app, fake } = shell;
    await app.press("打开切换");
    await app.waitUntil(() => row(shell, "host-choice:nas").includes("在线"));
    const release = fake.hold("session.open");
    await app.press("id:host-choice:nas");
    expect(row(shell, "host-choice:nas")).toContain("正在切换到「书房 NAS」…");
    expect(app.shows(sheet)).toBe(true);
    release();
    await app.waitFor(sheet, { state: "gone" });
  });

  test("从面板进入主机页", async () => {
    const { app } = await openDevices();
    await app.press("打开切换");
    await app.press("role:button[管理「书房 NAS」]");
    await app.waitFor("id:host-status");
    await app.waitFor("role:header[书房 NAS]");
  });
});
