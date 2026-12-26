// 「下载到」：换目标不丢输入；正在管理另一台主机时，它名册里的设备也能选，由它把链接发过去。
import { describe, expect, test } from "nsh/test";
import { BridgeError, type CaptureRequest, type FakeHost, sampleCapture } from "../../../bridge";
import { type LinkDeviceInfo, type LinkDispatchParams, METHOD, type RemoteDispatchParams } from "../../../shared/protocol";
import { folderSheetAt } from "../../../shell/__tests__/harness";
import { answer } from "../../devices/__tests__/harness";
import { cloudDevice, CONNECTED, linked, remoteTask } from "../../pairing/__tests__/harness";
import { APP_DIR, LINK, type Opened, openNewTask, openWith, settle, sheetGone } from "./harness";

async function start(opened: Opened): Promise<void> {
  await opened.app.press("id:new-start-button");
  await sheetGone(opened);
}

describe("主机", () => {
  test("换到另一台主机：输入保留，任务建在那台，提示去了哪里", async () => {
    const opened = await openWith(LINK);
    await opened.app.press("id:new-destination");
    await opened.app.press("id:destination-nas");
    await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
    expect(opened.app.value("id:new-input")).toBe(LINK);
    await start(opened);
    expect([opened.made("local"), opened.made("nas")]).toEqual([0, 1]);
    await opened.until("已添加到「书房 NAS」");
  });

  test("从提示条切换到那台主机：没连上时写明主机名和原因", async () => {
    const opened = await openWith(LINK);
    await opened.app.press("id:new-destination");
    await opened.app.press("id:destination-nas");
    await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
    await start(opened);
    await opened.until("已添加到「书房 NAS」");
    opened.fake.fail("session.open:nas", new BridgeError("timeout", "no answer", { retryable: true }), Infinity);
    await opened.app.press("role:button[切换过去]");
    await opened.until("无法连接「书房 NAS」· 连接超时");
  });

  test("主机连不上：留在表单写明原因，换回此手机即可下载", async () => {
    const opened = await openWith(LINK);
    await opened.app.press("id:new-destination");
    await opened.app.press("id:destination-desk");
    await opened.app.waitFor("id:new-remedy");
    expect(opened.app.enabled("id:new-start-button")).toBe(false);
    expect(opened.app.value("id:new-input")).toBe(LINK);
    await opened.app.press("id:new-destination");
    await opened.app.press("id:destination-local");
    await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
  });

  test("这次单独存到存储卡上时写明速度限制，换回默认位置后不再提（#1334）", async () => {
    const card = "/storage/1281-D69C";
    const slow = "速度受存储卡写入能力限制";
    const volume = { label: "SD", path: card, removable: true, freeBytes: 1024 ** 3, totalBytes: 1024 ** 4 };
    const opened = await openWith(LINK, {
      before(fake) {
        folderSheetAt(`${card}/Movies`)(fake);
        fake.handlers["files.storage"] = () => Promise.resolve({ defaultDir: APP_DIR, publicDir: null, volumes: [volume] });
      },
    });
    expect(opened.says(slow)).toBe(false);
    await opened.app.press("id:new-location");
    await opened.app.press("id:location-browse");
    await opened.app.press("id:folder-choose");
    await opened.until(slow);
    expect(opened.says("存储卡 › Movies")).toBe(true);

    await opened.app.press("id:new-location");
    await opened.app.press("id:location-default");
    await opened.app.waitUntil(() => !opened.says(slow));
  });
});

// -- 正在管理另一台主机 --

const OFFICE = linked({ fingerprint: "0ff1ce01", name: "办公室电脑" });
const TO_OFFICE = `link:${OFFICE.fingerprint}`;
const VIA_NAS = "经「书房 NAS」发送";

interface OnNas extends Opened {
  /** 各台主机发给设备的链接。 */
  sent: Record<"local" | "nas", string[]>;
}

/** 当前主机是「书房 NAS」；`phone` 与 `nas` 是两边各自的配对名册。`text` 缺省时不打开面板。 */
async function onNas(
  { phone = [], nas = [], text }: { phone?: LinkDeviceInfo[]; nas?: LinkDeviceInfo[]; text?: string },
  before?: (fake: FakeHost) => void,
): Promise<OnNas> {
  const sent: OnNas["sent"] = { local: [], nas: [] };
  const options = {
    before(fake: FakeHost) {
      void fake.handlers["hosts.setCurrent"]({ id: "nas" });
      for (const [hostId, linkedDevices] of [["local", phone], ["nas", nas]] as const) {
        const core = fake.core(hostId);
        core.replace({ ...core.snapshot, linkedDevices });
        core.respond(METHOD.AGENT_LINK_DISPATCH, (raw) => {
          sent[hostId].push((raw as LinkDispatchParams).url);
          return { taskId: "there" };
        });
      }
      before?.(fake);
    },
  };
  const opened = await (text === undefined ? openNewTask(options) : openWith(text, options));
  return { ...opened, sent };
}

async function openDestinations({ app }: Opened): Promise<void> {
  await app.press("id:new-destination");
  await app.waitFor("id:destination-sheet");
}

async function closeDestinations({ app }: Opened): Promise<void> {
  await app.press("id:destination-sheet >> role:button[关闭]");
  await app.waitFor("id:destination-sheet", { state: "gone" });
}

async function choose(opened: Opened, target: string): Promise<void> {
  await openDestinations(opened);
  await opened.app.press(`id:destination-${target}`);
  await closeDestinations(opened);
}

async function capture(opened: Opened, request: Partial<CaptureRequest>): Promise<void> {
  await opened.app.host.send("capture", sampleCapture({ id: "c1", links: [{ url: LINK, fileName: null, size: null }], ...request }));
  await opened.app.waitFor("id:new-input");
  await settle(opened);
}

test("选设备的一组写明发送的是下载任务，不让人以为能传文件（#1052）", async () => {
  const opened = await openWith(LINK);
  await openDestinations(opened);
  expect(opened.says("发送下载任务")).toBe(true);
  expect(opened.says("只发送链接、文件名和保存位置。")).toBe(true);
});

test("设备上的保存位置填到一半就关闭：先问，不会悄悄存到对方的默认位置", async () => {
  const opened = await onNas({ nas: [OFFICE], text: LINK });
  const DIR = "id:remote-dir";
  await choose(opened, TO_OFFICE);
  await opened.app.press("id:new-location");
  await opened.app.waitFor(DIR);
  await opened.app.type(DIR, "D:\\Movies");
  const asked = answer(opened, "继续编辑");
  await opened.app.press("id:remote-dir-sheet >> role:button[关闭]");
  await opened.app.waitUntil(() => asked.length === 1);
  expect(asked[0]?.message).toContain("保存位置");
  expect(opened.app.value(DIR)).toBe("D:\\Movies");
  await opened.app.press("id:remote-dir-save");
  await opened.app.waitFor(DIR, { state: "gone" });
  expect(asked).toHaveLength(1);

  await opened.app.press("id:new-location");
  await opened.app.waitFor(DIR);
  expect(opened.app.value(DIR)).toBe("D:\\Movies");
});

describe("当前主机代发", () => {
  test("只有它认识的设备：行内与摘要都写明经它发送，链接从它那里发出", async () => {
    const opened = await onNas({ nas: [OFFICE], text: LINK });
    await openDestinations(opened);
    expect(opened.app.accessibility(`id:destination-${TO_OFFICE}`)?.description).toBe(`${VIA_NAS} · 局域网`);
    await opened.app.press(`id:destination-${TO_OFFICE}`);
    await closeDestinations(opened);
    expect(opened.app.accessibility("id:new-destination")?.description).toContain(VIA_NAS);
    await start(opened);
    expect(opened.sent).toEqual({ local: [], nas: [LINK] });
  });

  test("按文件类型的规则选中它名册里的设备（#1244）：预选那台，由它发出", async () => {
    const opened = await onNas({ nas: [OFFICE] });
    await capture(opened, { suggestedTarget: TO_OFFICE });
    expect(opened.says(OFFICE.name)).toBe(true);
    await start(opened);
    expect(opened.sent).toEqual({ local: [], nas: [LINK] });
    expect(opened.made("nas")).toBe(0);
  });

  test("只在它那里登录账号时，指向账号设备的规则同样由它发出（#1244）", async () => {
    const received: RemoteDispatchParams[] = [];
    const opened = await onNas({}, (fake) => {
      const core = fake.core("nas");
      core.replace({ ...core.snapshot, cloudDevices: [cloudDevice()], cloudConnection: CONNECTED });
      core.respond(METHOD.AGENT_REMOTE_DISPATCH, (raw) => {
        received.push(raw as RemoteDispatchParams);
        return { task: remoteTask("new") };
      });
    });
    await capture(opened, { suggestedTarget: "cloud:pc" });
    await start(opened);
    expect(received.map(({ toDevice, url }) => ({ toDevice, url }))).toEqual([{ toDevice: "pc", url: LINK }]);
  });

  test("它断开时写明是哪台主机，内容留在表单；重新连上后照常发出", async () => {
    const opened = await onNas({ nas: [OFFICE], text: LINK });
    await choose(opened, TO_OFFICE);
    opened.fake.core("nas").crash({ code: "unavailable", message: "closed" });
    await opened.until("「书房 NAS」：");
    expect(opened.app.value("id:new-input")).toBe(LINK);

    await opened.app.press("id:new-remedy");
    await opened.app.waitUntil(() => !opened.app.shows("id:new-reason"));
    await start(opened);
    expect(opened.sent.nas).toEqual([LINK]);
  });

  test("链接里有密码：确认时连同代发的主机一起写明", async () => {
    const opened = await onNas({ nas: [OFFICE] });
    await capture(opened, { links: [{ url: "https://me:pw@files.example/a.iso", fileName: null, size: null }], suggestedTarget: TO_OFFICE });
    const messages: string[] = [];
    opened.app.onDialog((dialog) => {
      messages.push(dialog.message ?? "");
      return "取消";
    });
    await opened.app.press("id:new-start-button");
    await opened.app.waitUntil(() => messages.length === 1);
    expect(messages[0]).toContain("书房 NAS、办公室电脑会一起收到");
    expect(opened.sent.nas).toEqual([]);
  });
});

describe("两份名册里的同一台机器", () => {
  test("只列一次，由手机直接发", async () => {
    const opened = await onNas({ phone: [OFFICE], nas: [OFFICE], text: LINK });
    await openDestinations(opened);
    expect(opened.app.count(`id:destination-${TO_OFFICE}`)).toBe(1);
    await closeDestinations(opened);
    await choose(opened, TO_OFFICE);
    expect(opened.says(VIA_NAS)).toBe(false);
    await start(opened);
    expect(opened.sent).toEqual({ local: [LINK], nas: [] });
  });

  test("手机连不上它时改由当前主机发", async () => {
    const opened = await onNas({ phone: [{ ...OFFICE, online: false }], nas: [OFFICE], text: LINK });
    await choose(opened, TO_OFFICE);
    expect(opened.says(VIA_NAS)).toBe(true);
    await start(opened);
    expect(opened.sent).toEqual({ local: [], nas: [LINK] });
  });

  test("名册里的这部手机就是「此手机」：不另列；规则选中它时下载到本机，不说没有发送到", async () => {
    const opened = await onNas(
      { phone: [OFFICE], nas: [linked({ fingerprint: "f00dbabe", name: "Pixel 10", controllable: false, grantsControl: true })] },
      (fake) => fake.core().respond(METHOD.AGENT_LINK_CONTROL_CREDENTIAL, () => ({ token: "fdl1.f00dbabe.mac" })),
    );
    await capture(opened, { suggestedTarget: "link:f00dbabe", routingError: "captureRoutingTargetUnavailable" });
    expect(opened.says("没有发送到")).toBe(false);
    await openDestinations(opened);
    expect(opened.app.shows("id:destination-link:f00dbabe")).toBe(false);
    await closeDestinations(opened);
    await start(opened);
    expect([opened.made(), opened.made("nas")]).toEqual([1, 0]);
    expect(opened.sent).toEqual({ local: [], nas: [] });
  });
});
