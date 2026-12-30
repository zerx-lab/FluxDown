import { describe, expect, test } from "nsh/test";
import { BridgeError, type FakeMismatch } from "../../../bridge";
import type { Shell } from "../../../shell/__tests__/harness";
import { answer, openDevices, type OpenOptions, restarted, setUpdate, updatable } from "./harness";

const MIB = 1024 * 1024;
const section = ({ app }: Shell) => app.texts("id:host-update").join("");
const installs = ({ fake }: Shell) => fake.argsOf<unknown>("agent.update.install").length;

async function openNas(options?: OpenOptions): Promise<Shell> {
  const shell = await openDevices(options);
  await shell.app.press("打开 NAS");
  await shell.app.waitFor("id:host-update");
  return shell;
}

describe("更新协议相同的主机（#1469）", () => {
  /** 已检查出 v0.10.0，确认更新，正在下载。 */
  async function downloading(options?: OpenOptions): Promise<Shell> {
    const shell = await openNas({ ...options, before: (fake) => updatable(fake.core("nas")) });
    const dialogs = answer(shell, "更新主机");
    await shell.app.press("id:host-update-check");
    await shell.app.press("id:host-update-action");
    expect(dialogs[0]?.title).toBe("更新「书房 NAS」？");
    expect(dialogs[0]?.message).toContain("从 v0.9.0 更新到 v0.10.0。");
    expect(dialogs[0]?.message).toContain("进行中的任务会中断，重启后继续");
    await shell.app.waitFor("id:host-update-progress");
    return shell;
  }

  test("检查、确认、下载、安装、重启，直到新版本连上", async () => {
    const shell = await downloading();
    const { app, fake, until } = shell;
    const core = fake.core("nas");
    setUpdate(core, { downloadedBytes: 20 * MIB });
    await until("20.0\u00a0MB / 80.0\u00a0MB");
    setUpdate(core, { phase: "installing", downloadedBytes: 80 * MIB });
    await until("正在安装，装好后主机会重启。");
    expect(app.shows("role:button[取消]")).toBe(false);
    core.disconnect();
    await until("主机正在重启，启动后会自动连上。");
    restarted(core, "0.10.0");
    await until("「书房 NAS」已更新到 v0.10.0");
    expect(section(shell)).toContain("当前版本v0.10.0");
    expect(app.shows("id:host-update-progress")).toBe(false);
    expect(installs(shell)).toBe(1);
  });

  test("确认框里取消就不更新", async () => {
    const shell = await openNas({ before: (fake) => updatable(fake.core("nas")) });
    answer(shell, "取消");
    await shell.app.press("id:host-update-check");
    await shell.app.press("id:host-update-action");
    expect(installs(shell)).toBe(0);
    expect(section(shell)).toContain("可更新到 v0.10.0");
  });

  test("下载中可以取消；主机没答应时照实说明", async () => {
    const shell = await downloading();
    const { app, fake } = shell;
    fake.fail("agent.update.cancel", new BridgeError("unavailable", "busy"));
    await app.press("role:button[取消]");
    expect(section(shell)).toContain("没能取消，主机仍在下载更新。");
    await app.press("role:button[取消]");
    await app.waitFor("id:host-update-progress", { state: "gone" });
    await app.clock?.runFor(3_000);
    expect(section(shell)).toContain("可更新到 v0.10.0");
    expect(shell.says("没有更新成功")).toBe(false);
  });

  test("3 分钟没有回来：提示去主机检查，可以接着等", async () => {
    const shell = await downloading();
    const { app, fake, until } = shell;
    const core = fake.core("nas");
    core.disconnect();
    await app.clock?.runFor(170_000);
    expect(section(shell)).toContain("主机正在重启");
    await app.clock?.runFor(20_000);
    await until("3 分钟后仍未连上。请到主机上检查 FluxDown 是否已经启动。");
    await app.press("继续等待");
    await until("主机正在重启，启动后会自动连上。");
    restarted(core, "0.10.0");
    await app.clock?.runFor(3_000);
    await until("「书房 NAS」已更新到 v0.10.0");
    expect(installs(shell)).toBe(1);
  });

  test("超时之后主机自己回来：不再说它没有连上，之后断线也按普通离线说明", async () => {
    const shell = await downloading();
    const { app, fake, until } = shell;
    const core = fake.core("nas");
    core.disconnect();
    await app.clock?.runFor(190_000);
    await until("3 分钟后仍未连上");
    restarted(core, "0.10.0");
    await until("已连接");
    expect(shell.says("3 分钟后仍未连上")).toBe(false);
    fake.fail("session.open:nas", new BridgeError("unavailable", "connect ECONNREFUSED"), Infinity);
    core.crash({ code: "unavailable", message: "connection reset" });
    await until("请确认主机已开机");
    expect(shell.says("3 分钟后仍未连上")).toBe(false);
  });

  test("安装途中离开：回来还是同一次更新，结果也会告知", async () => {
    const shell = await downloading();
    const { app, fake, until } = shell;
    await app.back();
    await app.waitUntil(() => app.texts("id:device-host:nas").join("").includes("正在更新"));
    await app.press("id:device-host:nas");
    await app.waitFor("id:host-update-progress");
    await app.back();
    await app.press("role:tab[下载]");
    restarted(fake.core("nas"), "0.10.0");
    await until("「书房 NAS」已更新到 v0.10.0");
    expect(installs(shell)).toBe(1);
  });

  test("重启后版本没有变：说明没有更新成功", async () => {
    const shell = await downloading();
    const { fake, until } = shell;
    restarted(fake.core("nas"), "0.9.0");
    await until("主机重启过，但仍是 v0.9.0。");
    expect(section(shell)).toContain("「书房 NAS」没有更新成功");
  });

  test("安装失败：写出原因，可以再试", async () => {
    const shell = await downloading();
    const { app, fake, until } = shell;
    setUpdate(fake.core("nas"), { phase: "failed", installPending: false, failure: "verify", errorDetail: "sha256 mismatch" });
    await until("下载的更新包未通过校验，已丢弃。");
    await app.press("role:button[更新主机]");
    await app.waitFor("id:host-update-progress");
    expect(installs(shell)).toBe(2);
  });

  test("更新请求没有发出：直接说明，不去等主机重启", async () => {
    const shell = await openNas({ before: (fake) => updatable(fake.core("nas")) });
    const { app, fake, until } = shell;
    answer(shell, "更新主机");
    fake.fail("agent.update.install", new BridgeError("unavailable", "session is closed", { retryable: true, dispatchNotDelivered: true }));
    await app.press("id:host-update-check");
    await app.press("id:host-update-action");
    await until("「书房 NAS」没有更新成功");
    expect(app.shows("id:host-update-progress")).toBe(false);
  });

  test("没能检查：说明原因并能重试", async () => {
    const shell = await openNas({ before: (fake) => updatable(fake.core("nas")) });
    const { app, fake, until } = shell;
    fake.fail("agent.update.check", new BridgeError("timeout", "timed out"));
    await app.press("id:host-update-check");
    await until("没能检查更新");
    await app.press("role:button[重试]");
    await until("可更新到 v0.10.0");
  });

  const managed = [
    { installKind: "docker", says: "docker pull" },
    { installKind: "synology", says: "套件中心" },
  ] as const;
  for (const { installKind, says } of managed) {
    test(`${installKind} 管理的主机只给手动说明`, async () => {
      const shell = await openNas({ before: (fake) => updatable(fake.core("nas"), { installKind, manualReason: "managedPackage" }) });
      await shell.app.press("id:host-update-check");
      await shell.until("请在主机上更新到 v0.10.0");
      expect(section(shell)).toContain(says);
      expect(shell.app.shows("role:button[更新主机]")).toBe(false);
    });
  }
});

describe("更新协议不同的主机（#1469）", () => {
  const older: FakeMismatch = { hostVersion: "0.8.0", hostIsNewer: false };
  const mismatched = (mismatch: FakeMismatch) => openNas({ before: (fake) => fake.updates.mismatch("nas", mismatch) });

  test("主机较旧：从这里更新，重启后恢复正常", async () => {
    const shell = await mismatched(older);
    const { app, fake, until } = shell;
    await until("这台主机比应用旧");
    expect(shell.says("主机 v0.8.0，应用 v0.9.0。更新主机后就能连接。")).toBe(true);
    const dialogs = answer(shell, "更新主机");
    await app.press("role:button[更新主机]");
    expect(dialogs[0]?.message).toContain("从 v0.8.0 更新到 v0.9.0。");
    await app.waitFor("id:host-update-progress");
    fake.updates.progress("nas", { phase: "installing" });
    await until("正在安装，装好后主机会重启。");
    fake.updates.restart("nas");
    await until("主机正在重启，启动后会自动连上。");
    fake.updates.mismatch("nas", null);
    await app.waitUntil(() => app.texts("id:host-status").join("").includes("已连接"));
    expect(section(shell)).toContain("当前版本v0.9.0");
    expect(fake.argsOf<unknown>("hostUpdate.install").length).toBe(1);
  });

  test("主机较新：该更新的是应用", async () => {
    const { app, until } = await mismatched({ hostVersion: "1.0.0", hostIsNewer: true });
    await until("这台主机比应用新");
    await until("主机 v1.0.0，应用 v0.9.0。");
    expect(app.shows("role:button[更新主机]")).toBe(false);
    await app.press("role:button[更新应用]");
    await app.waitFor("role:header[设置页 update]");
  });

  test("读不到主机版本：两端都要更新", async () => {
    const { app, until } = await mismatched({ ...older, unreadable: true });
    await until("版本相差太大");
    expect(app.shows("role:button[更新主机]")).toBe(false);
  });

  test("Docker 里的主机只给手动说明", async () => {
    const { app, until } = await mismatched({ ...older, found: { installKind: "docker", manualReason: "managedPackage" } });
    await until("docker pull");
    expect(app.shows("role:button[更新主机]")).toBe(false);
  });
});
