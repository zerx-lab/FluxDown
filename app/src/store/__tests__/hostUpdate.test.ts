import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../bridge";
import type { FakeMismatch } from "../../bridge";
import type { TestStore } from "./harness";
import { settle, storeOn, withClock } from "./harness";

const OLD_HOST: FakeMismatch = { hostVersion: "0.8.0", hostIsNewer: false };

/** 当前主机是协议版本不同的 NAS，已完成首次判断。 */
async function onMismatch(mismatch: FakeMismatch): Promise<TestStore> {
  const store = storeOn({ currentId: "nas" });
  store.fake.updates.mismatch("nas", mismatch);
  expect(await store.session.start()).toBe(false);
  await settle();
  return store;
}

describe("判断该更新哪一端", () => {
  test("主机较旧：可以从这里更新，不占着连接", async () => {
    const { fake, hostUpdate } = await onMismatch(OLD_HOST);
    expect(hostUpdate.of("nas")?.stage).toBe("available");
    expect(hostUpdate.of("nas")?.hostVersion).toBe("0.8.0");
    expect(fake.updates.openLinks).toBe(0);
  });

  test("主机较新：该更新应用", async () => {
    const { fake, hostUpdate } = await onMismatch({ hostVersion: "1.0.0", hostIsNewer: true });
    expect(hostUpdate.of("nas")?.stage).toBe("appOlder");
    expect(fake.argsOf("hostUpdate.check")).toEqual([]);
    expect(fake.updates.openLinks).toBe(0);
  });

  test("读不到主机版本、主机不能自己更新", async () => {
    const unreadable = await onMismatch({ ...OLD_HOST, unreadable: true });
    expect(unreadable.hostUpdate.of("nas")?.stage).toBe("unreadable");
    const managed = await onMismatch({ ...OLD_HOST, found: { manualReason: "managedPackage" } });
    expect(managed.hostUpdate.of("nas")?.stage).toBe("manual");
  });

  test("更新连接因断网打不开时按普通连接失败处理", async () => {
    const store = storeOn({ currentId: "nas" });
    store.fake.updates.mismatch("nas", OLD_HOST);
    store.fake.fail("hostUpdate.open", new BridgeError("unavailable", "connection refused"));
    await store.session.start();
    await settle();
    expect(store.hostUpdate.of("nas")).toBe(null);
    expect(store.session.error()?.code).toBe("protocolIncompatible");
  });
});

describe("更新主机", () => {
  test("安装后等它重启，重新连上即完成", () =>
    withClock(async (clock) => {
      const { fake, session, hostUpdate } = await onMismatch(OLD_HOST);
      await hostUpdate.start("nas");
      expect(hostUpdate.of("nas")?.stage).toBe("downloading");
      fake.updates.progress("nas", { phase: "installing" });
      expect(hostUpdate.of("nas")?.stage).toBe("installing");

      fake.updates.restart("nas");
      fake.fail("session.open", new BridgeError("unavailable", "restarting"), 2);
      await clock.advance(6000);
      expect(hostUpdate.of("nas")?.stage).toBe("restarting");
      fake.updates.mismatch("nas", null);
      await clock.advance(3000);
      expect(session.phase()).toBe("ready");
      expect(hostUpdate.of("nas")).toBe(null);
      expect(fake.argsOf<unknown>("hostUpdate.install").length).toBe(1);
    }));

  test("主机一直不回来时停在超时，可以再等一轮", () =>
    withClock(async (clock) => {
      const { fake, session, hostUpdate } = await onMismatch(OLD_HOST);
      await hostUpdate.start("nas");
      fake.updates.restart("nas");
      fake.fail("session.open", new BridgeError("unavailable", "down"), Number.POSITIVE_INFINITY);
      await clock.advance(181_000);
      expect(hostUpdate.of("nas")?.stage).toBe("timedOut");

      void hostUpdate.start("nas");
      expect(hostUpdate.of("nas")?.stage).toBe("restarting");
      fake.heal("session.open");
      fake.updates.mismatch("nas", null);
      await clock.advance(3000);
      expect(session.phase()).toBe("ready");
      expect(hostUpdate.of("nas")).toBe(null);
    }));

  test("锁屏的时间不算等待：回来后接着重连，等满 3 分钟才算超时", () =>
    withClock(async (clock) => {
      const { fake, hostUpdate } = await onMismatch(OLD_HOST);
      await hostUpdate.start("nas");
      fake.updates.restart("nas");
      fake.fail("session.open", new BridgeError("unavailable", "down"), Number.POSITIVE_INFINITY);
      const attempts = () => fake.argsOf<unknown>("session.open").length;
      const before = attempts();

      clock.suspend(240_000);
      await clock.advance(0);
      expect([hostUpdate.of("nas")?.stage, attempts() - before]).toEqual(["restarting", 1]);
      await clock.advance(150_000);
      expect([hostUpdate.of("nas")?.stage, attempts() - before]).toEqual(["restarting", 51]);
      await clock.advance(30_000);
      expect(hostUpdate.of("nas")?.stage).toBe("timedOut");
    }));

  test("下载途中断线：重新接上进度，不重复安装", () =>
    withClock(async (clock) => {
      const { fake, hostUpdate } = await onMismatch(OLD_HOST);
      await hostUpdate.start("nas");
      fake.updates.mismatch("nas", { ...OLD_HOST, found: { phase: "downloading", installPending: true } });
      fake.updates.restart("nas");
      await clock.advance(3000);
      expect(hostUpdate.of("nas")?.stage).toBe("downloading");
      expect(fake.updates.openLinks).toBe(1);
      expect(fake.argsOf<unknown>("hostUpdate.install").length).toBe(1);
    }));

  test("主机拒绝安装时留下原因，可以再试", async () => {
    const { fake, hostUpdate } = await onMismatch(OLD_HOST);
    fake.fail("hostUpdate.install", new BridgeError("conflict", "another update is running"));
    await hostUpdate.start("nas");
    expect(hostUpdate.of("nas")?.stage).toBe("available");
    expect(hostUpdate.of("nas")?.error?.code).toBe("conflict");
    await hostUpdate.start("nas");
    expect(hostUpdate.of("nas")?.stage).toBe("downloading");
    expect(hostUpdate.of("nas")?.error).toBe(null);
  });
});
