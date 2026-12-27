import { describe, expect, test } from "nsh/test";
import { BridgeError, LOCAL_HOST_ID } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import {
  CAPABILITY_AGENT_DEVICE_LINK,
  type LinkDeviceInfo,
  type LinkDeviceParams,
  type LinkRenameParams,
} from "../../../shared/protocol";
import type { Shell } from "../../../shell/__tests__/harness";
import { cloudDevice, CONNECTED, linked, setLinked } from "../../pairing/__tests__/harness";
import { answer, openDevices, type OpenOptions, setAgent } from "./harness";

/** 这部手机的指纹：别的主机按它记下这部手机，手机签发的控制凭据里也写着。 */
const PHONE = "c0ffee01";
const PC = linked({ fingerprint: "pc", name: "卧室电脑" });
const SELF = linked({ fingerprint: PHONE, name: "Pixel 9", platform: "android", online: false, grantsControl: true });
const LOST = new BridgeError("unavailable", "connection closed", { retryable: true });
const REFUSED = new BridgeError("unauthorized", "HTTP 401");

interface NasOptions extends OpenOptions {
  devices: LinkDeviceInfo[];
  /** 手机凭配对管理它；缺省用访问密钥。 */
  paired?: boolean;
}

/** 主机改完名册后推送给每条会话。 */
const pushDevices = (core: FakeCore, change: (devices: LinkDeviceInfo[]) => LinkDeviceInfo[]) =>
  core.push({ type: "linkedDevicesChanged", data: change(core.snapshot.linkedDevices) });

/** 打开「书房 NAS」的主机页，`devices` 是它的配对名册。 */
async function openNas({ devices, paired = false, before, ...options }: NasOptions): Promise<Shell> {
  const shell = await openDevices({
    hosts: [{ id: "nas", name: "书房 NAS", endpoint: "192.168.1.20:17800", linkFingerprint: paired ? "b04e77d1" : null }],
    ...options,
    before: (fake) => {
      const [phone, nas] = [fake.core(), fake.core("nas")];
      setLinked(phone, [linked({ fingerprint: "b04e77d1", name: "书房 NAS", platform: "server" })]);
      phone.respond("agent.link.controlCredential", () => ({ token: `fdl1.${PHONE}.x` }));
      Object.assign(nas.hello, { capabilities: [CAPABILITY_AGENT_DEVICE_LINK] });
      setLinked(nas, devices);
      nas.respond("agent.link.remove", (params) => {
        const { fingerprint } = params as LinkDeviceParams;
        pushDevices(nas, (list) => list.filter((device) => device.fingerprint !== fingerprint));
        return { ok: true };
      });
      nas.respond("agent.link.rename", (params) => {
        const { fingerprint, name } = params as LinkRenameParams;
        pushDevices(nas, (list) =>
          list.map((device) => (device.fingerprint === fingerprint ? { ...device, name: name ?? device.name, customName: name } : device)),
        );
        return { ok: true };
      });
      before?.(fake);
    },
  });
  await shell.app.press("打开 NAS");
  await shell.app.waitFor("id:host-status");
  return shell;
}

/** 名称与说明连成一段。 */
const row = ({ app }: Shell, fingerprint: string) => app.texts(`id:host-paired:${fingerprint}`).join("");

async function choose({ app }: Shell, fingerprint: string, item: string): Promise<void> {
  await app.waitFor(`id:host-paired-more:${fingerprint}`);
  await app.press(`id:host-paired-more:${fingerprint}`);
  await app.waitFor(`role:menuitem[${item}]`);
  await app.press(`role:menuitem[${item}]`);
}

/** 认出这部手机要先问手机自己的引擎。 */
const recognised = (shell: Shell) => shell.app.waitUntil(() => row(shell, PHONE).includes("这台设备"));

describe("与主机配对的设备", () => {
  test("写出名称、平台、在线状态与能否控制它；认出这部手机，不说它离线", async () => {
    const shell = await openNas({
      devices: [
        PC,
        SELF,
        linked({ fingerprint: "box", name: "备用 NAS", platform: "server", online: false }),
        linked({ fingerprint: "old", name: "旧电脑", grantsControl: true, revoked: true }),
      ],
    });
    await recognised(shell);
    expect(row(shell, "pc")).toBe("卧室电脑Windows · 在线");
    expect(row(shell, PHONE)).toBe("Pixel 9Android · 这台设备 · 可以控制这台主机");
    expect(row(shell, "box")).toBe("备用 NAS服务器 · 离线");
    expect(row(shell, "old")).toBe("旧电脑Windows · 对方已解除配对");
  });

  test("没有配对的设备时说明；主机没有这项功能时整段不出现", async () => {
    const shell = await openNas({ devices: [] });
    await shell.until("还没有已配对的设备");
    const without = await openNas({ devices: [PC], before: (fake) => Object.assign(fake.core("nas").hello, { capabilities: [] }) });
    await without.app.waitFor("id:host-features");
    expect(without.app.shows("id:host-paired")).toBe(false);
  });

  test("断线时名册还在，只读，不说在线还是离线", async () => {
    const shell = await openNas({ devices: [PC], currentId: "nas" });
    const { app, fake } = shell;
    await app.waitFor("id:host-paired:pc");
    expect(app.enabled("id:host-paired-more:pc")).toBe(true);
    fake.core("nas").disconnect();
    await app.waitUntil(() => !app.enabled("id:host-paired-more:pc"));
    expect(row(shell, "pc")).toBe("卧室电脑Windows · 状态未知");
  });
});

describe("解除主机的配对", () => {
  test("另一台设备：写明两台机器与后果，只动这台主机的名册", async () => {
    const shell = await openNas({ devices: [{ ...PC, grantsControl: true }, SELF] });
    const { app, fake } = shell;
    const dialogs = answer(shell, "解除配对");
    await choose(shell, "pc", "解除配对");
    await app.waitFor("id:host-paired:pc", { state: "gone" });
    expect(dialogs[0]?.title).toBe("解除「书房 NAS」与「卧室电脑」的配对？");
    expect(dialogs[0]?.message).toContain("它也不能再控制「书房 NAS」");
    expect(fake.core("nas").snapshot.linkedDevices).toHaveLength(1);
    expect(fake.core(LOCAL_HOST_ID).snapshot.linkedDevices).toHaveLength(1);
  });

  test("主机先答复、名册后到：这一行离开之前一直是处理中，不能再按", async () => {
    const shell = await openNas({
      devices: [PC, SELF],
      before: (fake) => fake.core("nas").respond("agent.link.remove", () => ({ ok: true })),
    });
    const { app, fake } = shell;
    answer(shell, "解除配对");
    await choose(shell, "pc", "解除配对");
    await app.waitUntil(() => fake.argsOf("agent.link.remove").length === 1);
    await app.wait(300);
    expect(app.enabled("id:host-paired-more:pc")).toBe(false);
    expect(app.enabled(`id:host-paired-more:${PHONE}`)).toBe(true);
    pushDevices(fake.core("nas"), (list) => list.filter((device) => device.fingerprint !== "pc"));
    await app.waitFor("id:host-paired:pc", { state: "gone" });
  });

  test("对方已解除的记录直接删除，不再询问", async () => {
    const shell = await openNas({ devices: [linked({ fingerprint: "old", name: "旧电脑", revoked: true })] });
    const dialogs = answer(shell, "解除配对");
    await choose(shell, "old", "删除记录");
    await shell.until("还没有已配对的设备");
    expect(dialogs).toHaveLength(0);
  });

  for (const currentId of ["nas", LOCAL_HOST_ID]) {
    test(`这部手机（${currentId === "nas" ? "正连着它" : "当前是本机"}）：写明会连不上；主机随即断开不算失败，页面给出重新配对`, async () => {
      const shell = await openNas({
        devices: [PC, SELF],
        paired: true,
        currentId,
        before: (fake) => {
          const nas = fake.core("nas");
          nas.respond("agent.link.remove", () => {
            fake.fail("session.open:nas", REFUSED, Infinity);
            nas.disconnect();
            throw LOST;
          });
        },
      });
      const { app, fake, until } = shell;
      await recognised(shell);
      const dialogs = answer(shell, "解除配对");
      await choose(shell, PHONE, "解除配对");
      await app.waitUntil(() => fake.argsOf("agent.link.remove").length === 1);
      // 外壳重连时被拒绝，会话到此结束。
      await app.wait(500);
      fake.core("nas").crash({ code: "unauthorized", message: "HTTP 401" });
      await until("这台设备不能再管理它");
      expect(dialogs[0]?.message).toContain("解除后它连不上「书房 NAS」");
      expect(app.shows("role:button[重新配对]")).toBe(true);
      expect(app.shows("id:host-paired")).toBe(false);
      expect(shell.says("不确定有没有生效")).toBe(false);
    });
  }

  test("这部手机，但只是碰巧断线：配对还在，说明没有得到答复", async () => {
    const shell = await openNas({ devices: [SELF], paired: true });
    await recognised(shell);
    shell.fake.fail("agent.link.remove", LOST);
    answer(shell, "解除配对");
    await choose(shell, PHONE, "解除配对");
    await shell.until("与「书房 NAS」的连接中断，不确定有没有生效");
    expect(shell.app.enabled(`id:host-paired-more:${PHONE}`)).toBe(true);
  });

  test("这部手机用访问密钥连接：写明仍然可以管理，不说会连不上", async () => {
    const shell = await openNas({ devices: [SELF] });
    await recognised(shell);
    const dialogs = answer(shell, "解除配对");
    await choose(shell, PHONE, "解除配对");
    await shell.until("还没有已配对的设备");
    expect(dialogs[0]?.message).toContain("仍然可以管理「书房 NAS」");
    expect(dialogs[0]?.message).not.toContain("连不上");
  });
});

describe("重命名主机的配对设备", () => {
  test("只改这台主机名册里的备注，不动它账号里的名称", async () => {
    const shell = await openNas({
      devices: [linked({ fingerprint: "pc", name: "DESKTOP-42", cloudDeviceId: "pc" })],
      before: (fake) => setAgent(fake.core("nas"), { cloudDevices: [cloudDevice()], cloudConnection: CONNECTED }),
    });
    const { app, fake } = shell;
    await choose(shell, "pc", "重命名");
    await app.waitUntil(() => app.shows("id:rename-save") && app.enabled("id:rename-save"));
    expect(app.value("id:rename-name")).toBe("");
    expect(shell.says("只在「书房 NAS」上显示")).toBe(true);
    await app.type("id:rename-name", "客厅投影");
    await app.press("id:rename-save");
    await app.waitUntil(() => row(shell, "pc").startsWith("客厅投影"));
    expect(fake.argsOf("agent.link.rename")).toEqual([{ fingerprint: "pc", name: "客厅投影" }]);
    expect(fake.argsOf("agent.device.rename")).toEqual([]);
  });

  test("没有改成：原因写在面板里并写明主机；面板已关掉就改用提示条", async () => {
    const shell = await openNas({ devices: [PC] });
    const { app, fake, until } = shell;
    await choose(shell, "pc", "重命名");
    await app.waitUntil(() => app.shows("id:rename-save") && app.enabled("id:rename-save"));
    await app.type("id:rename-name", "客厅投影");
    fake.fail("agent.link.rename", LOST);
    await app.press("id:rename-save");
    await until("与「书房 NAS」的连接中断");
    expect(app.value("id:rename-name")).toBe("客厅投影");

    fake.fail("agent.link.rename", new BridgeError("timeout", "timed out", { retryable: true }));
    const release = fake.hold("agent.link.rename");
    await app.press("id:rename-save");
    await app.back();
    await app.waitFor("id:rename-sheet", { state: "gone" });
    release();
    await until("「书房 NAS」没有及时回应");
  });

  test("改到一半断线：说明在重连，不能保存", async () => {
    const shell = await openNas({ devices: [PC], currentId: "nas" });
    const { app, fake, until } = shell;
    await choose(shell, "pc", "重命名");
    await app.waitUntil(() => app.shows("id:rename-save") && app.enabled("id:rename-save"));
    fake.core("nas").disconnect();
    await until("与「书房 NAS」的连接断开了，正在重连");
    expect(app.enabled("id:rename-save")).toBe(false);
  });
});
