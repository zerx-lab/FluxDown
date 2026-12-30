import { describe, expect, test } from "nsh/test";
import { BridgeError, type HostCalls, LOCAL_HOST_ID } from "../../../bridge";
import type { LinkApproveParams, LinkControlCredentialParams, LinkDeviceParams, LinkPairFinishParams } from "../../../shared/protocol";
import { parseEndpoint } from "../endpoint";
import { linked, type Opened, openPairing, PEER, setLinked } from "./harness";

const finishes = ({ fake }: Opened) => fake.argsOf<LinkPairFinishParams>("agent.link.pairFinish").map(({ accept }) => accept);
const added = ({ fake }: Opened) => fake.argsOf<HostCalls["hosts.add"]["args"]>("hosts.add");
const begun = ({ fake }: Opened) => fake.argsOf("agent.link.pairBegin");

/** 打开面板，停在核对数字这一步。 */
async function toCompare(opened: Opened): Promise<void> {
  await opened.app.press("打开配对");
  await enter(opened);
}

/** 在已打开的面板里手动填地址与配对码。 */
async function enter({ app }: Opened): Promise<void> {
  await app.waitFor("id:pairing-address");
  await app.type("id:pairing-address", "192.168.1.9");
  await app.press("id:pairing-next");
  await app.waitFor("id:pairing-code");
  await app.type("id:pairing-code", "123456");
  await app.waitFor("id:pairing-digits");
}

const unfinished = (state: "confirming" | "paired", startedAt = Date.now()) => ({
  "mobile.pairing.unfinished": JSON.stringify([
    { fingerprint: PEER, name: "卧室电脑", endpoint: "http://192.168.1.9:17800", startedAt, known: false, state },
  ]),
});

describe("地址", () => {
  test("补协议与端口，保留路径前缀，认得 IPv6", () => {
    expect(parseEndpoint("192.168.1.9")?.endpoint).toBe("http://192.168.1.9:17800");
    expect(parseEndpoint("https://nas.example/fd/rpc?x=1")?.endpoint).toBe("https://nas.example:443/fd");
    expect(parseEndpoint("[fe80::1]:9000")?.endpoint).toBe("http://[fe80::1]:9000");
    for (const bad of ["", "a b", "host:99999", "ftp://host"]) expect(parseEndpoint(bad)).toBe(null);
  });
});

describe("发起配对", () => {
  test("核对一致后保存为主机", async () => {
    const opened = await openPairing();
    await toCompare(opened);
    expect(opened.says("482 913")).toBe(true);
    expect(begun(opened)).toEqual([{ address: "192.168.1.9", code: "123456", requestControl: true }]);
    expect(finishes(opened)).toEqual([]);
    await opened.app.press("id:pairing-match");
    await opened.app.waitFor("id:pairing-switch");
    expect(added(opened)).toEqual([
      { name: "卧室电脑", endpoint: "http://192.168.1.9:17800", accessKey: "fdl1.x.y", linkFingerprint: PEER },
    ]);
  });

  test("数字不一致：通知对方作废，并要求对方也取消", async () => {
    const opened = await openPairing();
    await toCompare(opened);
    await opened.app.press("id:pairing-mismatch");
    await opened.until("请在「卧室电脑」上也取消");
    await opened.app.waitUntil(() => finishes(opened).length === 1);
    expect(finishes(opened)).toEqual([false]);
    expect(added(opened)).toEqual([]);
  });

  test("关闭面板可以在后台继续，对方允许后仍保存主机", async () => {
    const opened = await openPairing();
    await toCompare(opened);
    const release = opened.fake.hold("agent.link.pairFinish");
    await opened.app.press("id:pairing-match");
    await opened.app.waitFor("id:pairing-cancel");
    await opened.app.back();
    await opened.app.press("id:pairing-background");
    await opened.app.waitUntil(() => !opened.app.shows("id:pairing-background"));
    expect(opened.app.shows("id:pairing-ongoing")).toBe(true);
    release();
    await opened.app.waitUntil(() => added(opened).length === 1);
    await opened.until("已配对卧室电脑");
  });

  test("配对后切换没有连上：从面板和从提示条都写明主机名和原因", async () => {
    const refuse = ({ fake }: Opened) =>
      fake.fail("session.open:host-1", new BridgeError("timeout", "no answer", { retryable: true }), Infinity);

    const panel = await openPairing();
    refuse(panel);
    await toCompare(panel);
    await panel.app.press("id:pairing-match");
    await panel.app.waitFor("id:pairing-switch");
    await panel.app.press("id:pairing-switch");
    await panel.until("无法连接「卧室电脑」· 连接超时");

    const background = await openPairing();
    refuse(background);
    await toCompare(background);
    const release = background.fake.hold("agent.link.pairFinish");
    await background.app.press("id:pairing-match");
    await background.app.waitFor("id:pairing-cancel");
    await background.app.back();
    await background.app.press("id:pairing-background");
    await background.app.waitUntil(() => !background.app.shows("id:pairing-background"));
    release();
    await background.until("已配对卧室电脑");
    await background.app.press("role:button[切换]");
    await background.until("无法连接「卧室电脑」· 连接超时");
  });

  test("取消之后才到的成功会被撤销，不留下配对", async () => {
    const opened = await openPairing();
    await toCompare(opened);
    const release = opened.fake.hold("agent.link.pairFinish");
    await opened.app.press("id:pairing-match");
    await opened.app.waitFor("id:pairing-cancel");
    await opened.app.press("id:pairing-cancel");
    release();
    await opened.app.waitUntil(() => opened.fake.argsOf("agent.link.remove").length === 1);
    expect(opened.fake.argsOf<LinkDeviceParams>("agent.link.remove")).toEqual([{ fingerprint: PEER }]);
    expect(added(opened)).toEqual([]);
  });

  test("断线中取消后重新配对：前一次的收尾不会撤掉新的配对", async () => {
    const opened = await openPairing();
    const { app, fake } = opened;
    await toCompare(opened);
    fake.fail("agent.link.pairFinish", new BridgeError("unavailable", "lost", { retryable: true }), 2);
    await app.press("id:pairing-match");
    await app.waitFor("id:pairing-cancel");
    await app.press("id:pairing-cancel");
    await app.waitUntil(() => finishes(opened).length === 2);
    await enter(opened);
    await app.press("id:pairing-match");
    await app.waitFor("id:pairing-switch");
    // 前一次每秒看一次名册。
    await app.wait(2_500);
    expect(fake.argsOf("agent.link.remove")).toEqual([]);
    expect(added(opened).length).toBe(1);
  });

  test("等待时断线：看名册确认结果，不重复配对", async () => {
    const opened = await openPairing();
    await toCompare(opened);
    opened.fake.fail("agent.link.pairFinish", new BridgeError("unavailable", "lost", { retryable: true }));
    // 应用的时钟由测试推进，会比这里的快；配对时间要晚于应用里的开始时间。
    setLinked(opened.core, [linked({ pairedAt: Math.floor(Date.now() / 1000) + 60 })]);
    await opened.app.press("id:pairing-match");
    await opened.app.waitFor("id:pairing-switch");
    expect(begun(opened).length).toBe(1);
    expect(finishes(opened)).toEqual([true]);
    expect(added(opened).length).toBe(1);
  });

  test("应用不可见时停止发现，回来后继续", async () => {
    const opened = await openPairing();
    const { app, fake } = opened;
    await app.press("打开配对");
    await app.waitUntil(() => fake.argsOf("lan.browse.start").length === 1);
    fake.emit("lifecycle", { visible: false });
    await app.waitUntil(() => fake.argsOf("lan.browse.stop").length === 1);
    fake.emit("lifecycle", { visible: true });
    await app.waitUntil(() => fake.argsOf("lan.browse.start").length === 2);
  });
});

describe("没收到对方的答复", () => {
  const ASK_MS = 5_000;
  const lost = () => new BridgeError("unavailable", "no answer", { reason: "pairingPeerUnreachable", retryable: true });
  const refused = (code: string, reason: string) => new BridgeError(code, "refused", { reason, retryable: false });
  const unfinishedRecord = ({ fake }: Opened) =>
    fake.argsOf<HostCalls["prefs.set"]["args"]>("prefs.set").at(-1)?.values["mobile.pairing.unfinished"];

  /** 双方核对后，手机一直收不到答复。 */
  async function toUnanswered(): Promise<Opened> {
    const opened = await openPairing();
    await toCompare(opened);
    opened.fake.fail("agent.link.pairFinish", lost(), Infinity);
    await opened.app.press("id:pairing-match");
    await opened.app.waitFor("id:pairing-ask-again");
    expect(opened.says("还没有收到「卧室电脑」的答复")).toBe(true);
    expect(unfinishedRecord(opened)).toContain(PEER);
    return opened;
  }

  test("挂起后回来立即再问，问到已配对就保存主机", async () => {
    const opened = await openPairing();
    const { app, fake } = opened;
    await toCompare(opened);
    const release = fake.hold("agent.link.pairFinish");
    await app.press("id:pairing-match");
    await app.waitFor("id:pairing-cancel");
    await app.back();
    await app.press("id:pairing-background");
    await app.waitFor("id:pairing-sheet", { state: "gone" });
    fake.emit("lifecycle", { visible: false });
    fake.fail("agent.link.pairFinish", lost());
    release();
    await app.clock!.runFor(90_000);
    expect(finishes(opened)).toEqual([true]);
    fake.emit("lifecycle", { visible: true });
    await app.clock!.runFor(1_000);
    expect(finishes(opened)).toEqual([true, true]);
    expect(added(opened).length).toBe(1);
    expect(begun(opened).length).toBe(1);
  });

  test("请求途中回到前台：失败后不等间隔，马上再问", async () => {
    const opened = await openPairing();
    const { app, fake } = opened;
    await toCompare(opened);
    const release = fake.hold("agent.link.pairFinish");
    await app.press("id:pairing-match");
    await app.waitFor("id:pairing-cancel");
    fake.emit("lifecycle", { visible: false });
    fake.emit("lifecycle", { visible: true });
    await app.clock!.runFor(100);
    expect(finishes(opened)).toEqual([true]);
    fake.fail("agent.link.pairFinish", lost());
    release();
    await app.clock!.runFor(1_000);
    expect(finishes(opened)).toEqual([true, true]);
  });

  test("网络恢复时立即再问；看着时每隔几秒问一次，没人看时不问", async () => {
    const opened = await toUnanswered();
    const { app, fake } = opened;
    const asked = () => finishes(opened).length;
    let before = asked();
    await app.clock!.runFor(ASK_MS + 500);
    expect(asked()).toBe(before + 1);

    fake.emit("lifecycle", { visible: false });
    await app.clock!.runFor(100);
    before = asked();
    await app.clock!.runFor(3 * ASK_MS);
    expect(asked()).toBe(before);
    await app.setNetworkState({ kind: "none" });
    await app.setNetworkState({ kind: "wifi" });
    await app.clock!.runFor(100);
    expect(asked()).toBe(before + 1);
  });

  test("点「再问一次」得知被拒绝：说明原因，不留记录", async () => {
    const opened = await toUnanswered();
    opened.fake.fail("agent.link.pairFinish", refused("conflict", "pairingRejected"));
    await opened.app.press("id:pairing-ask-again");
    await opened.until("对端拒绝了配对");
    expect(unfinishedRecord(opened)).toBe(null);
    expect(added(opened)).toEqual([]);
  });

  test("旧版电脑不记得结论：请用户在电脑上删除后重新配对", async () => {
    const opened = await toUnanswered();
    opened.fake.fail("agent.link.pairFinish", refused("notFound", "pairingSessionExpired"));
    await opened.app.press("id:pairing-ask-again");
    await opened.until("请在那里删除这台设备，然后重新配对");
    expect(unfinishedRecord(opened)).toBe(null);
    expect(added(opened)).toEqual([]);
  });

  test("旧版电脑不记得结论，但名册里已有它：照常保存主机", async () => {
    const opened = await toUnanswered();
    setLinked(opened.core, [linked({ pairedAt: Math.floor(Date.now() / 1000) + 3_600 })]);
    opened.fake.fail("agent.link.pairFinish", refused("notFound", "pairingSessionExpired"));
    await opened.app.press("id:pairing-ask-again");
    await opened.app.waitFor("id:pairing-switch");
    expect(added(opened).length).toBe(1);
  });

  test("满 10 分钟仍没有答复：停止再问，写明怎么办", async () => {
    const opened = await toUnanswered();
    await opened.app.clock!.runFor(601_000);
    expect(opened.says("请在那里删除这台设备，然后重新配对")).toBe(true);
    expect(unfinishedRecord(opened)).toBe(null);
    const asked = finishes(opened).length;
    await opened.app.clock!.runFor(3 * ASK_MS);
    expect(finishes(opened).length).toBe(asked);
  });

  test("取消后通知对方作废，不再问", async () => {
    const opened = await toUnanswered();
    await opened.app.press("id:pairing-cancel");
    await opened.app.clock!.runFor(100);
    const asked = finishes(opened);
    expect(asked.at(-1)).toBe(false);
    opened.fake.emit("lifecycle", { visible: false });
    opened.fake.emit("lifecycle", { visible: true });
    await opened.app.clock!.runFor(3 * ASK_MS);
    expect(finishes(opened)).toEqual(asked);
    expect(unfinishedRecord(opened)).toBe(null);
  });
});

describe("配对成功但版本不同", () => {
  /** 名册原本是空的，新加的是第一台。 */
  const NEW_HOST = "host-1";

  async function pairWith(hostIsNewer: boolean): Promise<Opened> {
    const opened = await openPairing();
    opened.fake.fail("hosts.add", new BridgeError("protocolIncompatible", "speaks another protocol"));
    opened.fake.updates.mismatch(NEW_HOST, { hostVersion: hostIsNewer ? "9.9.9" : "0.8.0", hostIsNewer });
    await toCompare(opened);
    await opened.app.press("id:pairing-match");
    await opened.until("已添加「卧室电脑」，但版本不同");
    return opened;
  }

  test("主机较旧：用同一份凭据直接保存，引导查看更新", async () => {
    const opened = await pairWith(false);
    const host = { name: "卧室电脑", endpoint: "http://192.168.1.9:17800", accessKey: "fdl1.x.y", linkFingerprint: PEER };
    expect(added(opened)).toEqual([host, { ...host, verify: false }]);
    expect(opened.fake.argsOf("agent.link.controlCredential")).toEqual([{ fingerprint: PEER, address: host.endpoint }]);
    await opened.until("更新主机后就能连接");
    expect(opened.app.shows("id:pairing-switch")).toBe(false);
    await opened.app.press("id:pairing-view-update");
    await opened.until(`主机页 ${NEW_HOST}`);
    expect(opened.app.shows(`id:pairing-pending:${PEER}`)).toBe(false);
  });

  test("应用较旧：引导更新应用", async () => {
    const opened = await pairWith(true);
    await opened.until("更新应用后就能连接");
    expect(opened.app.shows("id:pairing-view-update")).toBe(false);
    await opened.app.press("id:pairing-update-app");
    await opened.until("设置页 update");
  });

  test("其他失败不会跳过连接检查", async () => {
    const opened = await openPairing();
    opened.fake.fail("hosts.add", new BridgeError("unavailable", "refused", { retryable: true }));
    await toCompare(opened);
    await opened.app.press("id:pairing-match");
    await opened.app.waitFor("id:pairing-retry");
    expect(added(opened).length).toBe(1);
  });
});

describe("没有走完的配对", () => {
  test("连不上时留下待连接，重试不用再配对", async () => {
    const opened = await openPairing({
      before: (fake) => fake.fail("hosts.add", new BridgeError("unavailable", "refused", { retryable: true })),
    });
    await toCompare(opened);
    await opened.app.press("id:pairing-match");
    await opened.until("已与「卧室电脑」配对，待连接");
    await opened.app.back();
    await opened.app.waitFor(`id:pairing-pending:${PEER}`);
    await opened.app.press(`id:pairing-pending:${PEER}`);
    await opened.app.waitUntil(() => !opened.app.shows(`id:pairing-pending:${PEER}`));
    expect(added(opened).length).toBe(2);
    expect(begun(opened).length).toBe(1);
  });

  test("重启后名册里已有对方：直接保存主机", async () => {
    const opened = await openPairing({ prefs: unfinished("confirming"), agent: { linkedDevices: [linked()] } });
    await opened.app.waitUntil(() => added(opened).length === 1);
    expect(begun(opened)).toEqual([]);
    expect(finishes(opened)).toEqual([]);
  });

  test("重启后已过时限、名册里没有对方：清掉记录，不建主机", async () => {
    const opened = await openPairing({ prefs: unfinished("confirming", Date.now() - 600_000) });
    const cleared = () =>
      opened.fake
        .argsOf<HostCalls["prefs.set"]["args"]>("prefs.set")
        .some(({ values }) => values["mobile.pairing.unfinished"] === null);
    await opened.app.waitUntil(cleared);
    expect(added(opened)).toEqual([]);
    // 对方可能已显示配对成功：说明留在「设备」里，看过才消失。
    await opened.app.waitFor("id:pairing-ongoing");
    await opened.app.press("id:pairing-ongoing");
    await opened.until("请在那里删除这台设备，然后重新配对");
    await opened.app.back();
    await opened.app.waitFor("id:pairing-ongoing", { state: "gone" });
  });
});

describe("核对地址", () => {
  /** 名册两次探测的间隔。 */
  const REFRESH_MS = 3_000;
  const FINGERPRINT = "7f3a91c2";
  const found = (host: string) => ({ name: "卧室电脑", host, port: 17800, fingerprint: FINGERPRINT, source: "mdns" });
  const IMPOSTOR = found("192.168.1.66");
  const REAL = found("192.168.1.9");

  /** 从设备页点「添加主机」；冒充的地址通不过核对。 */
  async function addHost(discovered: ReturnType<typeof found>[], reason = "pairingSignatureInvalid"): Promise<Opened> {
    const opened = await openPairing({
      agent: { linkedDevices: [linked({ fingerprint: FINGERPRINT })], linkDiscovered: discovered },
    });
    opened.core.respond("agent.link.controlCredential", (params) => {
      if ((params as LinkControlCredentialParams).address?.includes(IMPOSTOR.host)) {
        throw new BridgeError("invalidArgument", "refused", { reason, retryable: false });
      }
      return { token: "fdl1.x.y" };
    });
    await opened.app.press("打开直连设备");
    await opened.app.waitFor("id:device-add-host");
    await opened.app.press("id:device-add-host");
    return opened;
  }
  const endpoints = (opened: Opened) => added(opened).map(({ endpoint }) => endpoint);

  test("同一指纹有几个地址：逐个核对，用第一个通过的", async () => {
    const opened = await addHost([IMPOSTOR, REAL]);
    await opened.app.waitFor("id:pairing-switch");
    expect(endpoints(opened)).toEqual(["http://192.168.1.9:17800"]);
  });

  test("只找到冒充的：写明没有添加、保留配对，重新查找时跳过它", async () => {
    const opened = await addHost([IMPOSTOR]);
    await opened.until("这个地址上的不是「卧室电脑」，没有添加");
    expect(added(opened)).toEqual([]);
    expect(opened.app.shows("id:pairing-retry")).toBe(false);
    const recorded = opened.fake.argsOf<HostCalls["prefs.set"]["args"]>("prefs.set").at(-1)?.values["mobile.pairing.unfinished"];
    expect(recorded).toContain(FINGERPRINT);
    await opened.app.press("id:pairing-find-again");
    await opened.until("正在查找「卧室电脑」");
    opened.core.replace({ ...opened.core.snapshot, linkDiscovered: [IMPOSTOR, REAL] });
    await opened.app.waitFor("id:pairing-switch");
    expect(endpoints(opened)).toEqual(["http://192.168.1.9:17800"]);
  });

  test("查不到时手动填新地址，不用再输配对码", async () => {
    const opened = await addHost([]);
    await opened.until("正在查找「卧室电脑」");
    await opened.app.type("id:pairing-address", "192.168.1.9");
    await opened.app.press("id:pairing-next");
    await opened.app.waitFor("id:pairing-switch");
    expect(endpoints(opened)).toEqual(["http://192.168.1.9:17800"]);
    expect(begun(opened)).toEqual([]);
  });

  test("发现列表里没有它：名册给出新地址后自动连上，更新原来的主机", async () => {
    const OLD = "http://192.168.1.50:17800";
    const NEW = "http://192.168.1.9:17800";
    const device = linked({ fingerprint: FINGERPRINT, online: false, address: "192.168.1.50:17800" });
    const opened = await openPairing({
      hosts: [{ id: "h1", name: "客厅主机", endpoint: OLD, linkFingerprint: FINGERPRINT }],
      agent: { linkedDevices: [device] },
    });
    const { app, core, fake } = opened;
    core.respond("agent.link.controlCredential", (params) => {
      if ((params as LinkControlCredentialParams).address === OLD) {
        throw new BridgeError("unavailable", "refused", { reason: "pairingPeerUnreachable", retryable: true });
      }
      return { token: "fdl1.x.y" };
    });
    // 第一次探测还没有找到；旧地址在线也不算。
    let rounds = 0;
    core.respond("agent.link.refresh", () => {
      rounds += 1;
      setLinked(core, [{ ...device, online: true, address: rounds === 1 ? "192.168.1.50:17800" : "192.168.1.9:17800" }]);
      return core.snapshot.linkedDevices;
    });

    await app.press("重新连接主机");
    await app.waitFor("id:pairing-find-again");
    expect(rounds).toBe(0);
    await app.press("id:pairing-find-again");
    await app.clock!.runFor(1_000);
    expect(rounds).toBe(1);
    expect(fake.argsOf("hosts.update")).toEqual([]);
    // 一次推进结束时推送才送进界面：先到下一次探测，再让面板显示结果。
    await app.clock!.runFor(REFRESH_MS);
    await app.clock!.runFor(500);
    expect(app.shows("id:pairing-switch")).toBe(true);

    const update = fake.argsOf<HostCalls["hosts.update"]["args"]>("hosts.update");
    expect(update).toEqual([{ id: "h1", endpoint: NEW, accessKey: "fdl1.x.y" }]);
    expect(added(opened)).toEqual([]);
    const asked = fake.argsOf<LinkControlCredentialParams>("agent.link.controlCredential").map(({ address }) => address);
    expect(asked).toEqual([OLD, NEW]);
    await app.clock!.runFor(2 * REFRESH_MS);
    expect(rounds).toBe(2);
  });

  test("应用不可见或面板关闭后不再探测", async () => {
    const opened = await addHost([]);
    const { app, fake } = opened;
    const rounds = () => fake.argsOf("agent.link.refresh").length;
    await opened.until("正在查找「卧室电脑」");
    await app.clock!.runFor(REFRESH_MS);
    const before = rounds();
    expect(before).toBeGreaterThan(1);
    fake.emit("lifecycle", { visible: false });
    await app.clock!.runFor(2 * REFRESH_MS);
    expect(rounds()).toBe(before);

    fake.emit("lifecycle", { visible: true });
    await app.clock!.runFor(100);
    const shown = rounds();
    expect(shown).toBeGreaterThan(before);
    await app.back();
    await app.waitFor("id:pairing-sheet", { state: "gone" });
    const closed = rounds();
    await app.clock!.runFor(2 * REFRESH_MS);
    expect(rounds()).toBe(closed);
  });

  test("地址连不上：可以重试", async () => {
    const opened = await addHost([IMPOSTOR], "pairingPeerUnreachable");
    await opened.app.waitFor("id:pairing-retry");
    expect(opened.says("无法连接该地址")).toBe(true);
    expect(added(opened)).toEqual([]);
  });
});

describe("收到的请求", () => {
  const request = {
    sessionId: "in-1",
    sas: "555111",
    peerName: "陌生设备",
    peerFingerprint: "ffff",
    requestsControl: true,
    expiresAtUnixMs: 0,
    ttlMs: 60_000,
  };

  test("换主机时收起请求面板，换回来重新弹出并写对主机", async () => {
    const opened = await openPairing({ hosts: [{ id: "nas", name: "书房 NAS", endpoint: "192.168.1.20:17800", linkFingerprint: null }] });
    opened.core.replace({ ...opened.core.snapshot, linkPairingRequests: [request] });
    await opened.app.waitFor("id:request-sheet");
    await opened.app.host.send("test.switchHost", "nas");
    await opened.app.waitFor("id:request-sheet", { state: "gone" });
    await opened.app.host.send("test.switchHost", LOCAL_HOST_ID);
    await opened.app.waitFor("id:request-accept");
    expect(opened.says("请求与「本机」配对")).toBe(true);
  });

  test("弹出核对界面，写明完全控制；可以拒绝", async () => {
    const opened = await openPairing();
    opened.core.respond("agent.link.approve", () => ({ ok: true }));
    opened.core.replace({ ...opened.core.snapshot, linkPairingRequests: [request] });
    await opened.app.waitFor("id:request-reject");
    expect(opened.says("555 111")).toBe(true);
    expect(opened.says("请求完全控制")).toBe(true);
    await opened.app.press("id:request-reject");
    await opened.app.waitUntil(() => !opened.app.shows("id:request-sheet"));
    expect(opened.fake.argsOf<LinkApproveParams>("agent.link.approve")).toEqual([{ sessionId: "in-1", accept: false }]);
  });

  test("请求在别处结束后说明原因，不能再允许", async () => {
    const opened = await openPairing();
    opened.core.replace({ ...opened.core.snapshot, linkPairingRequests: [request] });
    await opened.app.waitFor("id:request-accept");
    opened.core.replace({ ...opened.core.snapshot, linkPairingRequests: [] });
    await opened.until("这个请求已经结束");
    expect(opened.app.shows("id:request-accept")).toBe(false);
  });

  const answers = ({ fake }: Opened) => fake.argsOf<LinkApproveParams>("agent.link.approve");
  const REJECTED = { sessionId: "in-1", accept: false };

  test("iOS 下滑视为拒绝：面板留着等主机答复，答复后才关", async () => {
    const opened = await openPairing({ platform: "ios" });
    opened.core.respond("agent.link.approve", () => ({ ok: true }));
    opened.core.replace({ ...opened.core.snapshot, linkPairingRequests: [request] });
    await opened.app.waitFor("id:request-reject");
    const release = opened.fake.hold("agent.link.approve");
    await opened.app.back();
    // 不推进时钟：面板一直都在，不是收起后又放回来的。
    expect(opened.app.shows("id:request-sheet")).toBe(true);
    expect(answers(opened)).toEqual([REJECTED]);
    release();
    await opened.app.waitUntil(() => !opened.app.shows("id:request-sheet"));
  });

  test("iOS 下滑时拒绝没有发成：面板留着写明原因，再下滑直接关", async () => {
    const opened = await openPairing({ platform: "ios" });
    opened.fake.fail("agent.link.approve", new BridgeError("unavailable", "lost", { retryable: true }), 1);
    opened.core.replace({ ...opened.core.snapshot, linkPairingRequests: [request] });
    await opened.app.waitFor("id:request-reject");
    await opened.app.back();
    await opened.until("配对失败");
    expect(opened.app.shows("id:request-sheet")).toBe(true);
    await opened.app.back();
    await opened.app.waitUntil(() => !opened.app.shows("id:request-sheet"));
    expect(answers(opened)).toEqual([REJECTED]);
  });
});

test("iOS 配对进行中下滑：面板留在原位并询问，可以回去接着核对", async () => {
  const opened = await openPairing({ platform: "ios" });
  await toCompare(opened);
  await opened.app.back();
  // 不推进时钟：面板一直都在，不是收起后又放回来的。
  expect(opened.app.shows("id:pairing-sheet")).toBe(true);
  expect(opened.app.shows("id:pairing-background")).toBe(true);
  await opened.app.press("id:pairing-back");
  expect(opened.app.shows("id:pairing-match")).toBe(true);
});
