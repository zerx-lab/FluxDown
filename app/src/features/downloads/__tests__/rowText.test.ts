// 失败的行怎样写原因：与详情页同一套说法，商店版不露出这个版本没有的功能。
import { expect, test } from "nsh/test";
import { createFakeHost } from "../../../bridge/fake/host";
import type { TaskDto } from "../../../shared/protocol";
import { TASK_STATUS } from "../../../shared/protocol";
import { openFixture } from "../../../shell/__tests__/harness";
import { numbered, openDownloads, setTasks } from "./harness";

const failed = (index: number, errorMessage: string, patch: Partial<TaskDto> = {}): TaskDto =>
  numbered(index, { status: TASK_STATUS.error, completedAt: "", errorMessage, ...patch });

test("完整版：写解释后的原因，不写主机的原文与标签", async () => {
  const { app, says } = await openDownloads({
    before: (core) =>
      setTasks(core, [
        failed(0, "HTTP 403 Forbidden"),
        failed(1, "error sending request: operation timed out [net:dns]"),
        failed(2, "[插件] 需要登录后才能解析\n    at resolve (plugin.js:12)"),
      ]),
  });
  const rows = ["服务器拒绝了请求（403）", "找不到服务器", "需要登录后才能解析"];
  for (const [index, reason] of rows.entries()) {
    expect([reason, says(reason)]).toEqual([reason, true]);
    // 读屏念的与看到的一致。
    expect(app.accessibility(`id:row-l:n-${index}`)?.description).toContain(reason);
  }
  for (const raw of ["Forbidden", "error sending request", "[net:", "[插件]", "plugin.js"]) expect([raw, says(raw)]).toEqual([raw, false]);
});

test("错误再长，行高也不超过两行原因", async () => {
  const { app } = await openDownloads({
    before: (core) => setTasks(core, [failed(0, `[插件] ${"很长的说明".repeat(60)}`), failed(1, `[插件] ${"两行的说明".repeat(8)}`)]),
  });
  const height = (index: number) => app.layout(`id:row-l:n-${index}`)!.height;
  expect(height(0)).toBe(height(1));
});

test("商店版的装配：列表行没有插件、BT、eD2K 字样", async () => {
  const fake = createFakeHost({ currentId: "nas", params: { flavor: "store", platform: "ios" } });
  const messages = [
    "[插件] 解析失败",
    "BT add torrent failed: bad info dictionary",
    "BitTorrent is disabled",
    "ED2K: no sources found",
    "eD2k server rejected the login",
  ];
  const urls = [undefined, "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a", "torrent-file://a.torrent", "ed2k://|file|a.bin|1024|0123456789abcdef0123456789abcdef|/"];
  setTasks(
    fake.core("nas"),
    // 还没有文件名的行用链接作标题。
    messages.map((message, index) => failed(index, message, urls[index] === undefined ? {} : { url: urls[index], fileName: "" })),
  );
  const { app } = await openFixture(fake, "../../../../App.store.tsx", { platform: "ios" });
  for (const index of messages.keys()) await app.waitFor(`id:row-l:n-${index}`);
  const shown = app.texts();
  expect(shown.filter((text) => text === "下载中断，原因不明").length).toBe(4);
  expect(shown).toContain("暂时没有可用的来源");
  const spoken = messages.map((_, index) => app.accessibility(`id:row-l:n-${index}`)).flatMap((row) => [row?.label ?? "", row?.description ?? ""]);
  expect([...shown, ...spoken].filter((text) => /插件|plugin|\bBT\b|torrent|magnet|ed2k/i.test(text))).toEqual([]);
});
