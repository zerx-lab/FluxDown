// 下载完的种子里的单个文件：打开、分享，以及不能这样做的原因。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import { type BtFilesDto, METHOD, type TaskDto } from "../../../shared/protocol";
import type { StartOptions } from "../../group/__tests__/harness";
import { placeOfFile } from "../task/files";
import { downloading, openSection, patchTask } from "./harness";

const FILES: BtFilesDto["files"] = [
  { index: 0, path: "disc/a.iso", size: 2048, downloaded: 2048, priority: 1 },
  { index: 1, path: "disc/b.txt", size: 1024, downloaded: 0, priority: 0 },
];
const listed = (core: FakeCore) => core.respond(METHOD.DAEMON_TASK_BT_FILES, () => ({ editable: false, files: FILES }));

test("点按打开；「更多」与长按是同一组动作，可以分享", async () => {
  const { app, core, fake } = await openSection("文件", listed);
  const { saveDir, fileName } = core.task("t-seed");
  const path = `${saveDir}/${fileName}/disc/a.iso`;
  await app.waitFor("id:bt-more-f:0");
  await app.press("text:a.iso");
  await app.waitUntil(() => fake.argsOf("files.open").length === 1);
  await app.press("id:bt-more-f:0");
  await app.press("role:menuitem[分享文件]");
  await app.waitUntil(() => fake.argsOf("files.share").length === 1);
  await app.longPress("text:a.iso");
  await app.press("role:menuitem[打开文件]");
  await app.waitUntil(() => fake.argsOf("files.open").length === 2);
  expect(fake.argsOf("files.open")).toEqual([{ path }, { path }]);
  expect(fake.argsOf("files.share")).toEqual([{ paths: [path] }]);
  // 没有选择下载的文件不在手机上。
  expect(app.shows("id:bt-more-f:1")).toBe(false);
});

test("分享时文件已经不在，写明原因", async () => {
  const { app, fake, until } = await openSection("文件", listed);
  const reason = "“a.iso”不存在，可能已被移动或删除。";
  fake.fail("files.share", new BridgeError("notFound", "file not found", undefined, reason));
  await app.waitFor("id:bt-more-f:0");
  await app.press("id:bt-more-f:0");
  await app.press("role:menuitem[分享文件]");
  await until(reason);
});

describe("不给动作，写明原因", () => {
  const BLOCKED: readonly [title: string, reason: string, patch: Partial<TaskDto>, options?: StartOptions][] = [
    ["文件在另一台主机上", "文件在「书房 NAS」上", {}, { currentId: "nas" }],
    ["还没下完", "下载完成后才能打开和分享", downloading],
    ["文件已经移走", "文件已移走或删除", { fileMissing: true }],
  ];
  for (const [title, reason, patch, options] of BLOCKED) {
    test(title, async () => {
      const { app, until } = await openSection(
        "文件",
        (core) => {
          patchTask(core, patch);
          listed(core);
        },
        options,
      );
      await until(reason);
      await until("a.iso");
      expect(app.shows("id:bt-more-f:0")).toBe(false);
    });
  }
});

describe("文件的位置", () => {
  /** 没有任务目录：选中的文件直接放在保存目录里，第一个不下载。 */
  const flatFiles = ["readme.txt", "a.iso", "b.tar.gz", "LICENSE"].map((path, index) => ({
    index,
    path,
    size: 1,
    downloaded: Math.min(index, 1),
    priority: Math.min(index, 1),
  }));

  test("与主机的落盘规则一致；可能编过号的给出编号后的名字", () => {
    const [, first, second, bare] = flatFiles as [unknown, ...BtFilesDto["files"]];
    const folder = { saveDir: "/dl/", fileName: "合集", isDirectory: true };
    expect(placeOfFile(folder, flatFiles, second!)).toEqual({ path: "/dl/合集/b.tar.gz", numbered: null });
    // 保存目录里原来就有 a.iso，主机把新的另起了名字。
    const flat = { saveDir: "/dl", fileName: "a (1).iso", isDirectory: false };
    expect(placeOfFile(flat, flatFiles, first!)).toEqual({ path: "/dl/a (1).iso", numbered: null });
    expect(placeOfFile(flat, flatFiles, second!)).toEqual({ path: "/dl/b.tar.gz", numbered: "/dl/b.tar (1).gz" });
    expect(placeOfFile(flat, flatFiles, bare!)).toEqual({ path: "/dl/LICENSE", numbered: "/dl/LICENSE (1)" });
  });

  test("保存目录里有同名文件时不猜，改为打开文件夹；没有时照常打开", async () => {
    let twins = ["/dl/b.tar (1).gz"];
    const { app, fake, until } = await openSection("文件", (core, fake) => {
      patchTask(core, { saveDir: "/dl", isDirectory: false, fileName: "a.iso" });
      core.respond(METHOD.DAEMON_TASK_BT_FILES, () => ({ editable: false, files: flatFiles }));
      fake.handlers["files.canOpen"] = (args) => {
        const found = twins.includes((args as { path: string }).path);
        return Promise.resolve({ file: found, folder: found });
      };
    });
    await app.waitFor("id:bt-more-f:2");
    await app.press("text:b.tar.gz");
    await until("分不清哪个是这个任务下载的");
    expect(fake.argsOf("files.open")).toEqual([]);
    await app.press("role:button[打开所在文件夹]");
    await app.waitUntil(() => fake.argsOf("files.openFolder").length === 1);
    twins = [];
    await app.press("text:b.tar.gz");
    await app.waitUntil(() => fake.argsOf("files.open").length === 1);
    expect(fake.argsOf("files.open")).toEqual([{ path: "/dl/b.tar.gz" }]);
  });
});
