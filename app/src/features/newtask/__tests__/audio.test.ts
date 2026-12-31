// 声音在另一个文件里的链接（只有内置浏览器会给）：逐个建任务带上音轨，不发给只收链接的设备。
import { describe, expect, test } from "nsh/test";
import { type CaptureLink, sampleCapture } from "../../../bridge";
import { METHOD } from "../../../shared/protocol";
import { LINK, type Opened, openNewTask, settle, sheetGone } from "./harness";

const VIDEO = "https://cdn.example/v/1-video.m4s?sig=a";
const AUDIO = "https://cdn.example/v/1-audio.m4s?sig=b";
const VIDEO2 = "https://cdn.example/v/2-video.m4s";
const AUDIO2 = "https://cdn.example/v/2-audio.m4s";
const PLAIN = "https://files.example/debian.iso";

const link = (url: string, audioUrl?: string, fileName: string | null = null): CaptureLink => ({
  url,
  fileName,
  size: 1024,
  ...(audioUrl === undefined ? {} : { audioUrl }),
});

async function capture(links: CaptureLink[]): Promise<Opened> {
  const opened = await openNewTask();
  opened.fake.core().respond(METHOD.DAEMON_TASK_CREATE, () => ({ taskId: "paired" }));
  await opened.app.host.send("capture", sampleCapture({ id: "c1", source: "browser", links }));
  await opened.app.waitFor("id:new-input");
  await settle(opened);
  return opened;
}

const TITLE = "画面和声音会分开保存";
const ACTION = "role:button[前往组件设置]";

/** 某台主机回报它的 FFmpeg 状态。 */
const ffmpeg = ({ fake }: Opened, source: string, managedSupported = true, hostId = "local") =>
  fake.core(hostId).daemon({
    type: "componentsChanged",
    data: [{ component: "ffmpeg", status: { source, path: "", version: "", managedVersion: "", systemPath: "", managedSupported } }],
  });

const separate = ({ fake }: Opened) => fake.argsOf<{ request: { url: string; audioUrl?: string } }>(METHOD.DAEMON_TASK_CREATE);
const together = (opened: Opened) => opened.requests().flatMap(({ items }) => items.map(({ url }) => url));

describe("主机没有 FFmpeg 时的说明", () => {
  test("主机说没装才提示，装好后消失", async () => {
    const opened = await capture([link(VIDEO, AUDIO)]);
    ffmpeg(opened, "none");
    await opened.until(TITLE);
    expect(opened.says("本机没有安装 FFmpeg")).toBe(true);
    expect(opened.app.shows(ACTION)).toBe(true);
    ffmpeg(opened, "managed");
    await opened.app.waitFor(ACTION, { state: "gone" });
    expect(opened.says(TITLE)).toBe(false);
  });

  test("主机没回报组件状态时不提示", async () => {
    const opened = await capture([link(VIDEO, AUDIO)]);
    opened.fake.core().daemon({ type: "componentsChanged", data: [] });
    await settle(opened);
    expect(opened.says(TITLE)).toBe(false);
  });

  test("没有单独音轨的下载不提示", async () => {
    const opened = await capture([link(LINK), link(PLAIN)]);
    ffmpeg(opened, "none");
    await settle(opened);
    expect(opened.says(TITLE)).toBe(false);
  });

  test("这台手机装不了时只说明会分成两个文件，不给动作", async () => {
    const opened = await capture([link(VIDEO, AUDIO)]);
    ffmpeg(opened, "none", false);
    await opened.until("这台手机装不了 FFmpeg");
    expect(opened.app.shows(ACTION)).toBe(false);
  });

  test("看的是任务要建在的主机：换过去之后跟着它的状态", async () => {
    const opened = await capture([link(VIDEO, AUDIO)]);
    const { app } = opened;
    ffmpeg(opened, "system");
    ffmpeg(opened, "none", true, "nas");
    await settle(opened);
    expect(opened.says(TITLE)).toBe(false);
    await app.press("id:new-destination");
    await app.waitFor("id:destination-sheet");
    await app.press("id:destination-nas");
    await app.waitFor("id:destination-sheet", { state: "gone" });
    await opened.until(TITLE);
    expect(opened.says("书房 NAS 没有安装 FFmpeg")).toBe(true);
  });
});

describe("带音轨的链接", () => {
  test("单个：带 audioUrl 逐个建，不走批量接口，也不去探测画面那一份", async () => {
    const opened = await capture([link(VIDEO, AUDIO, "极光.mp4")]);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(separate(opened)).toMatchObject([{ request: { url: VIDEO, audioUrl: AUDIO, fileName: "极光.mp4" } }]);
    expect(opened.requests()).toEqual([]);
    expect(opened.fake.argsOf("daemon.link.probe")).toEqual([]);
  });

  test("和普通链接混在一批：各带各的音轨，普通链接不带", async () => {
    const opened = await capture([link(VIDEO, AUDIO), link(LINK), link(VIDEO2, AUDIO2), link(PLAIN)]);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(separate(opened).map(({ request }) => [request.url, request.audioUrl])).toEqual([
      [VIDEO, AUDIO],
      [VIDEO2, AUDIO2],
    ]);
    expect(together(opened)).toEqual([LINK, PLAIN]);
    for (const { common } of opened.requests()) expect("audioUrl" in common).toBe(false);
  });

  test("没装 FFmpeg 不拦下载", async () => {
    const opened = await capture([link(VIDEO, AUDIO)]);
    ffmpeg(opened, "none");
    await opened.until(TITLE);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(separate(opened).map(({ request }) => request.audioUrl)).toEqual([AUDIO]);
  });

  test("发给只收链接的设备：先说明没有声音，同意了才发", async () => {
    const opened = await capture([link(VIDEO, AUDIO)]);
    const { app, fake } = opened;
    const target = "link:7f3a91c2";
    fake.core().respond(METHOD.AGENT_LINK_DISPATCH, () => ({ taskId: "there" }));
    const messages: string[] = [];
    app.onDialog((dialog) => {
      messages.push(dialog.message ?? "");
      return "取消";
    });
    await app.press("id:new-destination");
    await app.waitFor("id:destination-sheet");
    await app.press(`id:destination-${target}`);
    await app.press("id:destination-sheet >> role:button[关闭]");
    await app.waitFor("id:destination-sheet", { state: "gone" });
    await app.press("id:new-start-button");
    await app.waitUntil(() => messages.length === 1);
    expect(messages[0]).toContain("声音是单独的文件");
    expect(fake.argsOf(METHOD.AGENT_LINK_DISPATCH)).toEqual([]);
  });
});
