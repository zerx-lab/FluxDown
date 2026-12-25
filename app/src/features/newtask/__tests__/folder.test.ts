// 新目录还在确认时不能提交，否则会存到原来的目录。
import { describe, expect, test } from "nsh/test";
import type { DirectoryCheck } from "../../../bridge";
import type { FakeHost } from "../../../bridge/fake/host";
import { folderSheetAt } from "../../../shell/__tests__/harness";
import { LINK, type Opened, openNewTask, openSheet, openWith, sheetGone } from "./harness";

const MOVIES = "/storage/emulated/0/Movies";
const DEFAULT = "/storage/emulated/0/Download";
const CHECKING = "正在检查保存位置";

const result = (writable: boolean): DirectoryCheck => ({ writable, needsAccess: false, removable: false, freeBytes: null });

/** 选目录的面板停在 `MOVIES`；对它的确认停在半途，直到 `answer` 给出结果。 */
function heldCheck() {
  let known: DirectoryCheck | null = null;
  let resume = (_: DirectoryCheck): void => {};
  return {
    before: (fake: FakeHost): void => {
      folderSheetAt(MOVIES)(fake);
      // 提交前还会再查一次选好的目录，那时直接回答。
      fake.handlers["files.checkDirectory"] = (args) => {
        const isMovies = typeof args === "object" && args !== null && "path" in args && args.path === MOVIES;
        if (!isMovies) return Promise.resolve(result(true));
        return known === null ? new Promise<DirectoryCheck>((resolve) => (resume = resolve)) : Promise.resolve(known);
      };
    },
    answer: (check: DirectoryCheck): void => {
      known = check;
      resume(check);
    },
  };
}

async function choose(opened: Opened): Promise<void> {
  await opened.app.press("id:new-location");
  await opened.app.press("id:location-browse");
  await opened.app.press("id:folder-choose");
  await opened.until(CHECKING);
}

const savedTo = (opened: Opened) => opened.requests().map(({ common }) => common.saveDir);

describe("新目录还在确认", () => {
  test("两个按钮都不能按；确认好之后存到新目录", async () => {
    const { before, answer } = heldCheck();
    const opened = await openWith(LINK, { before });
    const { app } = opened;
    await choose(opened);
    expect([app.enabled("id:new-start-button"), app.enabled("id:new-later")]).toEqual([false, false]);
    answer(result(true));
    await app.waitUntil(() => app.enabled("id:new-start-button"));
    expect(opened.says(CHECKING)).toBe(false);
    await app.press("id:new-start-button");
    await sheetGone(opened);
    expect(savedTo(opened)).toEqual([MOVIES]);
  });

  test("新目录不能写：写明原因，按钮恢复，仍是原来的目录", async () => {
    const { before, answer } = heldCheck();
    const opened = await openWith(LINK, { before });
    const { app } = opened;
    await choose(opened);
    answer(result(false));
    await app.waitUntil(() => app.enabled("id:new-start-button"));
    expect(opened.says("无法保存到这个文件夹")).toBe(true);
    expect(app.texts("id:new-location").join()).toContain("内部存储 › Download");
    expect(opened.says(CHECKING)).toBe(false);
    expect(opened.says(MOVIES)).toBe(false);
  });

  test("迟迟没有结果：几秒后放开并说明没有改用，晚到的结果不再生效", async () => {
    const { before, answer } = heldCheck();
    const opened = await openWith(LINK, { before });
    const { app } = opened;
    await choose(opened);
    await app.clock!.runFor(4000);
    expect(app.enabled("id:new-start-button")).toBe(false);
    await app.clock!.runFor(1500);
    await opened.until("没有改用它，保存位置不变");
    answer(result(true));
    await app.press("id:new-start-button");
    await sheetGone(opened);
    expect(savedTo(opened)).toEqual([DEFAULT]);
  });

  test("「粘贴并下载」不能按", async () => {
    const { before, answer } = heldCheck();
    const opened = await openNewTask({ clipboard: LINK, before });
    await openSheet(opened);
    await choose(opened);
    expect(opened.app.enabled("id:new-paste-start")).toBe(false);
    answer(result(true));
    await opened.app.waitUntil(() => opened.app.enabled("id:new-paste-start"));
    await opened.app.press("id:new-paste-start");
    await sheetGone(opened);
    expect(savedTo(opened)).toEqual([MOVIES]);
  });

  test("先点了「粘贴并下载」，剪贴板回答时还在确认：填进来，不提交到原来的目录", async () => {
    let paste = (): void => {};
    const { before, answer } = heldCheck();
    const opened = await openNewTask({
      before: (fake) => {
        before(fake);
        fake.handlers["clipboard.read"] = () => new Promise((resolve) => (paste = () => resolve({ text: LINK })));
      },
    });
    const { app } = opened;
    await openSheet(opened);
    await app.press("id:new-paste-start");
    await choose(opened);
    paste();
    await app.waitUntil(() => app.value("id:new-input") === LINK);
    expect(opened.requests()).toEqual([]);
    answer(result(true));
    await app.waitUntil(() => app.enabled("id:new-start-button"));
    await app.press("id:new-start-button");
    await sheetGone(opened);
    expect(savedTo(opened)).toEqual([MOVIES]);
  });
});
