// 发给设备的几种结果同时出现时各说各的；离线的账号设备照常发出。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import type { FakeHost } from "../../../bridge/fake/host";
import { type LinkDispatchParams, METHOD, type RemoteDispatchParams } from "../../../shared/protocol";
import { cloudDevice, CONNECTED, remoteTask } from "../../pairing/__tests__/harness";
import { type Opened, openNewTask, openSheet, settle, sheetGone } from "./harness";

const A = "https://files.example/a.zip";
const B = "https://files.example/b.zip";
const C = "https://files.example/c.zip";
/** 样例里的「客厅电脑」，局域网直连。 */
const LIVING_ROOM = "link:7f3a91c2";

/** 填好链接，选一台设备，点「发送」。 */
async function sendTo(target: string, links: readonly string[], before: (fake: FakeHost) => void): Promise<Opened> {
  const opened = await openNewTask({ before });
  await openSheet(opened);
  await opened.app.paste("id:new-input", { text: links.join("\n") });
  await opened.app.press("id:new-destination");
  await opened.app.waitFor("id:destination-sheet");
  await opened.app.press(`id:destination-${target}`);
  await opened.app.press("id:destination-sheet >> role:button[关闭]");
  await opened.app.waitFor("id:destination-sheet", { state: "gone" });
  await settle(opened);
  await opened.app.press("id:new-start-button");
  return opened;
}

const sentOver = ({ fake }: Opened): string[] => fake.argsOf<LinkDispatchParams>(METHOD.AGENT_LINK_DISPATCH).map(({ url }) => url);

describe("发给设备的结果", () => {
  test("确定没有送到的留在表单并写明原因，没有回音的单独说明，都不自动重发", async () => {
    const opened = await sendTo(LIVING_ROOM, [A, B, C], (fake) =>
      fake.core().respond(METHOD.AGENT_LINK_DISPATCH, (raw) => {
        const { url } = raw as LinkDispatchParams;
        if (url === A) throw new BridgeError("unavailable", "offline", { dispatchNotDelivered: true });
        if (url === B) throw new BridgeError("timeout", "no receipt");
        return { taskId: "there" };
      }),
    );
    await opened.until("1 个链接可能已经送到");
    expect(opened.app.value("id:new-input")).toBe(A);
    expect(opened.app.shows("id:new-reason")).toBe(true);
    await opened.app.clock!.runFor(60_000);
    expect(sentOver(opened)).toEqual([A, B, C]);
  });

  test("发送时对方刚好离线：写对方设备的原因，不说成没有连上发出的主机", async () => {
    const opened = await sendTo(LIVING_ROOM, [A], (fake) =>
      fake.core().respond(METHOD.AGENT_LINK_DISPATCH, () => {
        throw new BridgeError("unavailable", "offline", { reason: "peerOffline", dispatchNotDelivered: true });
      }),
    );
    await opened.until("该设备当前离线");
    expect(opened.says("没有连上")).toBe(false);
    expect(opened.app.value("id:new-input")).toBe(A);
  });

  test("途中引擎停了：正在发的那条无法确认，没能发出去的算没有送到", async () => {
    const opened = await sendTo(LIVING_ROOM, [A, B, C], (fake) =>
      fake.core().respond(METHOD.AGENT_LINK_DISPATCH, (raw) => {
        if ((raw as LinkDispatchParams).url === A) return { taskId: "there" };
        fake.core().crash({ code: "internal", message: "engine stopped" });
        throw new BridgeError("unavailable", "connection lost", { retryable: true });
      }),
    );
    await opened.until("1 个链接可能已经送到");
    expect(opened.app.value("id:new-input")).toBe(C);
    expect(opened.says("已停止发送")).toBe(false);
  });

  test("离线的账号设备照常发出，说明上线后开始", async () => {
    const opened = await sendTo("cloud:pc", [A], (fake) => {
      const core = fake.core();
      core.replace({ ...core.snapshot, cloudDevices: [cloudDevice({ isOnline: false })], cloudConnection: CONNECTED });
      core.respond(METHOD.AGENT_REMOTE_DISPATCH, () => ({ task: remoteTask("new") }));
    });
    await sheetGone(opened);
    expect(opened.fake.argsOf<RemoteDispatchParams>(METHOD.AGENT_REMOTE_DISPATCH).map(({ url }) => url)).toEqual([A]);
    await opened.until("上线后开始执行");
  });
});
