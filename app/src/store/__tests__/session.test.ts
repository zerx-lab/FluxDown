import { effect, signal } from "nsh";
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../bridge";
import type { DaemonEvent } from "../../shared/protocol";
import { countUpdates, settle, storeOn } from "./harness";

describe("切换主机", () => {
  test("连上之前一直显示原主机，成功后换过去并记住", async () => {
    const { fake, session, hosts } = storeOn();
    await session.start();
    const release = fake.hold("session.open");
    const switching = session.switchTo("nas");
    await settle();
    expect(session.hostId()).toBe("local");
    expect(session.phase()).toBe("ready");
    expect(session.switching()).toBe("nas");

    release();
    expect(await switching).toBe("switched");
    await settle();
    expect(session.hostId()).toBe("nas");
    expect(hosts.current().name).toBe("书房 NAS");
    expect(session.switching()).toBe(null);
    expect(fake.argsOf("hosts.setCurrent")).toEqual([{ id: "nas" }]);
    expect([fake.sessions("local"), fake.sessions("nas")]).toEqual([0, 1]);
  });

  test("失败留在原主机，原因记在目标主机名下，再连上后清除", async () => {
    const { fake, session, hosts } = storeOn();
    await session.start();
    fake.fail("session.open", new BridgeError("unavailable", "connection refused"));
    expect(await session.switchTo("nas")).toBe("failed");
    expect(session.hostId()).toBe("local");
    expect(session.phase()).toBe("ready");
    expect(hosts.failure("nas")?.code).toBe("unavailable");
    expect(hosts.failure("local")).toBe(null);
    expect(fake.argsOf("hosts.setCurrent")).toEqual([]);

    expect(await session.switchTo("nas")).toBe("switched");
    expect(hosts.failure("nas")).toBe(null);
  });

  test("连上之后先问：选择留下时关闭新会话，当前主机不变", async () => {
    const { fake, session, hosts } = storeOn();
    await session.start();
    const asked: string[] = [];
    let answer = false;
    session.guardSwitch(async (hostId) => {
      asked.push(`${hostId}，当时在 ${session.hostId()}`);
      return answer;
    });
    expect(await session.switchTo("nas")).toBe("kept");
    await settle();
    expect([session.hostId(), session.switching()]).toEqual(["local", null]);
    expect([fake.sessions("local"), fake.sessions("nas")]).toEqual([1, 0]);
    expect(hosts.failure("nas")).toBe(null);
    expect(fake.argsOf("hosts.setCurrent")).toEqual([]);

    fake.fail("session.open", new BridgeError("unavailable", "connection refused"));
    expect(await session.switchTo("nas")).toBe("failed");
    answer = true;
    expect(await session.switchTo("nas")).toBe("switched");
    expect(asked).toEqual(["nas，当时在 local", "nas，当时在 local"]);
  });

  test("等回答期间又选了别的主机：按后一次来，不留下会话", async () => {
    const { fake, session } = storeOn();
    await session.start();
    let answer: (agreed: boolean) => void = () => {};
    session.guardSwitch(() => new Promise((resolve) => (answer = resolve)));
    const first = session.switchTo("nas");
    await settle();
    expect(await session.switchTo("local")).toBe("switched");
    answer(true);
    expect(await first).toBe("superseded");
    await settle();
    expect([session.hostId(), session.switching()]).toEqual(["local", null]);
    expect([fake.sessions("local"), fake.sessions("nas")]).toEqual([1, 0]);
  });

  test("被后来的切换取代时不换过去，也不留下会话", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const release = fake.hold("session.open");
    const first = session.switchTo("nas");
    const second = session.switchTo("local");
    release();
    expect(await first).toBe("superseded");
    expect(await second).toBe("switched");
    await settle();
    expect(session.hostId()).toBe("local");
    expect(session.switching()).toBe(null);
    expect([fake.sessions("local"), fake.sessions("nas")]).toEqual([1, 0]);
  });

  test("切换途中原主机被移除，换过去后不留多余的会话", async () => {
    const { fake, session, hosts } = storeOn({ currentId: "nas" });
    await session.start();
    const release = fake.hold("session.open");
    const switching = session.switchTo("local");
    await hosts.remove("nas");
    release();
    expect(await switching).toBe("switched");
    await settle();
    expect(session.phase()).toBe("ready");
    expect([fake.sessions("local"), fake.sessions("nas")]).toEqual([1, 0]);
  });


  test("移除当前主机后回到本机", async () => {
    const { fake, session, hosts } = storeOn({ currentId: "nas" });
    await session.start();
    expect(session.hostId()).toBe("nas");
    await hosts.remove("nas");
    await settle();
    expect(session.hostId()).toBe("local");
    expect(session.phase()).toBe("ready");
    expect(fake.sessions("nas")).toBe(0);
  });

  test("改了当前主机的密钥就重新连接", async () => {
    const { fake, session, hosts } = storeOn({ currentId: "nas" });
    await session.start();
    await hosts.update({ id: "nas", accessKey: "new-key" });
    await settle();
    expect(fake.argsOf("session.open")).toEqual([{ hostId: "nas" }, { hostId: "nas" }]);
    expect(session.phase()).toBe("ready");
    await hosts.update({ id: "nas", name: "NAS" });
    await settle();
    expect(fake.argsOf<unknown>("session.open").length).toBe(2);
  });
});

describe("启动与重连", () => {
  test("名册取不到时说明原因，重试后恢复", async () => {
    const { fake, session } = storeOn();
    fake.fail("hosts.list", new BridgeError("ioError", "roster unreadable"));
    expect(await session.start()).toBe(false);
    expect(session.phase()).toBe("failed");
    expect(session.error()?.code).toBe("ioError");
    await session.retry();
    expect(session.phase()).toBe("ready");
  });

  test("回到前台时不等退避，立即重连", async () => {
    const { fake, session } = storeOn();
    await session.start();
    fake.core().disconnect();
    fake.emit("lifecycle", { visible: false });
    expect(fake.argsOf<unknown>("session.retry").length).toBe(0);
    fake.emit("lifecycle", { visible: true });
    await settle();
    expect(fake.argsOf<unknown>("session.retry").length).toBe(1);
  });
});

describe("登录被撤销", () => {
  test("每次撤销都能看到原因，换主机后没有", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const updates = countUpdates(() => session.revoked());
    expect(session.revoked()).toBe(null);
    fake.core().push({ type: "sessionRevoked", data: "sessionExpired" }, { type: "sessionChanged", data: null });
    expect(session.revoked()).toEqual({ seq: 1, reason: "sessionExpired" });
    fake.core().push({ type: "sessionRevoked", data: "sessionExpired" });
    expect([session.revoked()?.seq, updates()]).toEqual([2, 2]);
    await session.switchTo("nas");
    expect(session.revoked()).toBe(null);
  });
});

describe("任务日志推送", () => {
  test("按任务成批交付；整份快照之后提示补取；换主机后接到新主机", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const heard: (number[] | null)[] = [];
    const watching = signal(true);
    effect(() => {
      if (watching()) session.onTaskActivity("t-iso", (entries) => heard.push(entries?.map(({ id }) => id) ?? null));
    });
    const added = (taskId: string, id: number): DaemonEvent => ({
      type: "taskActivityAdded",
      data: { id, taskId, timestampMs: 0, kind: "note", message: "", status: null },
    });

    fake.core().daemon(added("t-iso", 1), added("t-photo", 2), added("t-iso", 3));
    fake.core().reconnect();
    expect(heard.splice(0)).toEqual([[1, 3], null]);

    await session.switchTo("nas");
    fake.core().daemon(added("t-iso", 4));
    fake.core("nas").daemon(added("t-iso", 5));
    expect(heard.splice(0)).toEqual([[5]]);

    watching.set(false);
    fake.core("nas").daemon(added("t-iso", 6));
    expect(heard).toEqual([]);
  });
});

describe("临时会话", () => {
  test("另开一条，用完关闭，不影响当前主机", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const target = await session.openTarget("nas");
    expect(target.settings.text("default_save_dir")).toBe("/volume1/downloads");
    expect(session.hostId()).toBe("local");
    await target.close();
    await settle();
    expect([fake.sessions("local"), fake.sessions("nas")]).toEqual([1, 0]);
  });

  test("目标就是当前主机时共用，关闭它不断开当前会话", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const target = await session.openTarget("local");
    await target.close();
    await settle();
    expect(fake.argsOf<unknown>("session.open").length).toBe(1);
    expect(session.phase()).toBe("ready");
  });

  test("当前主机也可以另开一条，换主机时它不受影响", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const target = await session.openTarget("local", { own: true });
    expect(target.sessionId() === session.sessionId()).toBe(false);
    await session.switchTo("nas");
    await settle();
    expect([target.data.phase(), fake.sessions("local")]).toEqual(["ready", 1]);
    await target.close();
    await settle();
    expect(fake.sessions("local")).toBe(0);
  });

  test("连不上时拒绝并给出原因", async () => {
    const { fake, session, hosts } = storeOn();
    await session.start();
    fake.fail("session.open", new BridgeError("timeout", "no answer"));
    const error = await session.openTarget("nas").catch((reason: unknown) => reason);
    expect(error instanceof BridgeError && error.code).toBe("timeout");
    expect(hosts.failure("nas")?.code).toBe("timeout");
  });
});
