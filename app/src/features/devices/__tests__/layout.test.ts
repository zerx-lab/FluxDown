import { describe, expect, test } from "nsh/test";
import { BridgeError, type SavedHost } from "../../../bridge";
import { CAPABILITY_AGENT_DEVICE_LINK } from "../../../shared/protocol";
import { linked } from "../../pairing/__tests__/harness";
import { answer, openDevices, overflowing, setAgent, setUpdate, updatable } from "./harness";

const WINDOWS = [
  { name: "小屏", width: 320, height: 480, fontScale: 1 },
  { name: "小屏大字号", width: 320, height: 640, fontScale: 1.6 },
  { name: "手机大字号", width: 390, height: 844, fontScale: 1.6 },
  { name: "平板", width: 840, height: 900, fontScale: 1 },
];
const LONG = "书房里那台一直开着的旧服务器（双盘位，千兆网口）".repeat(3);
const HOSTS: SavedHost[] = [
  { id: "nas", name: LONG, endpoint: `https://${"behind-the-reverse-proxy.".repeat(5)}example.com:443/fluxdown/web`, linkFingerprint: null },
  { id: "desk", name: "Workstation-with-a-very-long-unbroken-name-0123456789", endpoint: "http://[2001:db8:85a3::8a2e:370:7334]:17800", linkFingerprint: "b04e77d1" },
];

for (const { name, ...open } of WINDOWS) {
  describe(`${name}：${open.width} × ${open.height}，字号 ${open.fontScale}`, () => {
    const { width } = open;

    test("设备首页与切换面板：长名称、更新标记、各种状态都放得下", async () => {
      const shell = await openDevices({
        open,
        hosts: HOSTS,
        before: (fake) => {
          setUpdate(fake.core("nas"), { phase: "available", hasUpdate: true, latestVersion: "0.10.0-rc.12" });
          setAgent(fake.core(), { linkedDevices: [linked({ name: LONG }), linked({ fingerprint: "ee", name: "旧手机", revoked: true })] });
        },
      });
      const { app } = shell;
      await app.press("打开切换");
      await app.waitUntil(() => app.texts("id:host-choice:nas").join("").includes("在线"));
      expect(overflowing(shell, width)).toEqual([]);
      await app.press("id:host-choice:desk");
      await shell.until("无法连接到 FluxDown 服务。");
      expect(overflowing(shell, width)).toEqual([]);
      await app.back();
      await app.waitFor("role:header[切换主机]", { state: "gone" });

      await app.press("role:tab[设备]");
      await app.waitFor("id:device-host:nas");
      expect(overflowing(shell, width)).toEqual([]);
      const title = app.layout("id:device-host:nas >> nth=0")!;
      expect(title.width).toBeGreaterThan(120);
    });

    test("添加主机：长地址的说明与失败横幅", async () => {
      const shell = await openDevices({ open });
      const { app, fake, until } = shell;
      await app.press("打开添加");
      expect(overflowing(shell, width)).toEqual([]);
      await app.press("id:add-purpose-manage");
      await app.waitFor("id:add-host-address");
      await app.type("id:add-host-address", HOSTS[0]!.endpoint);
      await app.type("id:add-host-key", "k".repeat(64));
      fake.fail("hosts.add", new BridgeError("protocolIncompatible", "x".repeat(200)));
      await app.press("id:add-host-connect");
      await until("这台主机与应用的版本不同");
      expect(overflowing(shell, width)).toEqual([]);
      const button = app.layout("id:add-host-connect")!;
      expect(button.y + button.height <= open.height).toBe(true);
    });

    test("主机页：配对的设备、更新说明、确认后的进度", async () => {
      const shell = await openDevices({
        open,
        hosts: HOSTS,
        before: (fake) => {
          const nas = fake.core("nas");
          Object.assign(nas.hello, { capabilities: [CAPABILITY_AGENT_DEVICE_LINK] });
          setAgent(nas, {
            linkedDevices: [
              linked({ name: LONG, grantsControl: true }),
              linked({ fingerprint: "ee", name: HOSTS[1]!.name, revoked: true }),
            ],
          });
          updatable(nas, {
            notes: [{ version: "0.10.0", publishedAt: "2026-12-20T00:00:00Z", body: `### 修复\n- ${"断点续传".repeat(30)}\n  - ${"a".repeat(80)}\n\n${LONG}` }],
          });
        },
      });
      const { app, until } = shell;
      answer(shell, "更新主机");
      await app.press("打开 NAS");
      await app.waitFor("id:host-paired:ee");
      expect(overflowing(shell, width)).toEqual([]);
      await app.press("id:host-update-check");
      await app.press("id:host-update-notes");
      await until("修复");
      expect(overflowing(shell, width)).toEqual([]);
      await app.press("id:host-update-action");
      await app.waitFor("id:host-update-progress");
      expect(overflowing(shell, width)).toEqual([]);
    });

    test("德文：切换面板、添加主机、设备首页与主机页", async () => {
      const shell = await openDevices({
        open,
        prefs: { "mobile.locale": "de" },
        before: (fake) => {
          updatable(fake.core("nas"));
          fake.heal("session.open:desk");
          fake.updates.mismatch("desk", { hostVersion: "0.8.0", hostIsNewer: false });
        },
      });
      const { app } = shell;
      const closed = async (sheet: string) => {
        await app.back();
        await app.waitFor(sheet, { state: "gone" });
      };
      await app.waitFor("role:tab[Geräte]");
      await app.press("打开切换");
      await app.waitFor("id:host-choice:desk");
      expect(overflowing(shell, width)).toEqual([]);
      await closed("id:host-choice:desk");

      await app.press("打开添加");
      await app.press("id:add-purpose-manage");
      await app.waitFor("id:add-host-address");
      expect(overflowing(shell, width)).toEqual([]);
      await closed("id:add-host-address");

      await app.press("打开 NAS");
      await app.press("id:host-update-check");
      await app.waitFor("id:host-update-action");
      expect(overflowing(shell, width)).toEqual([]);
      // 平板的列表在左栏；手机要先返回。
      if (!app.shows("id:devices-hosts")) await app.back();
      await app.waitFor("id:device-host:desk");
      expect(overflowing(shell, width)).toEqual([]);
      // 手机上这一行可能在底部栏后面；平板的列表不满一屏，不能滚动。
      if (width < 720) await app.scroll("id:devices-hosts", 160);
      await app.press("id:device-host:desk");
      await app.waitFor("id:host-update");
      expect(overflowing(shell, width)).toEqual([]);
    });

    test("主机页：离线横幅，不显示原始错误", async () => {
      const shell = await openDevices({
        open,
        hosts: HOSTS,
        before: (fake) => fake.fail("session.open:desk", new BridgeError("unavailable", `connect ${"x".repeat(200)}`), Infinity),
      });
      const { app, until, says } = shell;
      await app.press("打开工作站");
      await until("请确认主机已开机");
      expect(says("connect xxx")).toBe(false);
      expect(overflowing(shell, width)).toEqual([]);
    });
  });
}
