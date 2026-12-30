// 一个链接解析出一批文件：只提交所选；空清单与超时照常建任务；改了链接或关了面板后迟到的结果不生效。
import { describe, expect, test } from "nsh/test";
import type { FakeHost } from "../../../../bridge/fake/host";
import { type CreateGroupRequest, METHOD, type ResolvePreviewResponse } from "../../../../shared/protocol";
import { LINK, type Opened, openWith, settle, sheetGone } from "../../../newtask/__tests__/harness";

const PREVIEW: ResolvePreviewResponse = {
  name: "合集",
  sourceUrl: LINK,
  error: "",
  pluginId: "a@video",
  items: [
    { id: "1", name: "a.mkv", path: "", size: 100, variants: [] },
    { id: "2", name: "b.srt", path: "", size: 10, variants: [] },
    { id: "3", name: "c.mkv", path: "extra", size: 50, variants: [] },
  ],
};

const host = (preview: ResolvePreviewResponse) => (fake: FakeHost) => {
  const core = fake.core();
  core.respond(METHOD.DAEMON_GROUP_RESOLVE_PREVIEW, () => preview);
  core.respond(METHOD.DAEMON_GROUP_CREATE, () => ({ groupId: "g1", taskIds: ["g1-a", "g1-c"] }));
};

const start = ({ app }: Opened): Promise<void> => app.press("id:new-start-button");
const grouped = ({ fake }: Opened) => fake.argsOf<CreateGroupRequest>(METHOD.DAEMON_GROUP_CREATE);
const looked = ({ fake }: Opened) => fake.argsOf(METHOD.DAEMON_GROUP_RESOLVE_PREVIEW);

/** 停在「正在检测文件清单」；返回放行主机答复的函数。 */
async function startHeld(): Promise<{ opened: Opened; release: () => void }> {
  let release = () => {};
  const opened = await openWith(LINK, {
    before: (fake) => {
      host(PREVIEW)(fake);
      release = fake.hold(METHOD.DAEMON_GROUP_RESOLVE_PREVIEW);
    },
  });
  await start(opened);
  await opened.until("正在检测文件清单");
  return { opened, release };
}

describe("文件清单", () => {
  test("默认全选；只提交勾选的文件，目录整棵勾选", async () => {
    const opened = await openWith(LINK, { before: host(PREVIEW) });
    const { app } = opened;
    await start(opened);
    await app.waitFor("id:files-confirm");
    expect(app.enabled("id:files-confirm")).toBe(true);
    await app.press("id:files-check-b.srt");
    await app.press("id:files-check-extra");
    await app.press("id:files-check-extra");
    await app.press("id:files-confirm");
    await sheetGone(opened);
    const [request] = grouped(opened);
    expect(request?.items).toEqual([
      { resolverItem: "1", fileName: "a.mkv", relPath: "", size: 100 },
      { resolverItem: "3", fileName: "c.mkv", relPath: "extra", size: 50 },
    ]);
    expect([request?.sourceUrl, request?.groupName, request?.resolverPluginId, request?.startPaused]).toEqual([
      LINK,
      "合集",
      "a@video",
      false,
    ]);
    expect(opened.requests()).toEqual([]);
  });

  test("返回时回到表单，什么也不建", async () => {
    const opened = await openWith(LINK, { before: host(PREVIEW) });
    const { app } = opened;
    await start(opened);
    await app.waitFor("id:files-confirm");
    await app.back();
    await app.waitFor("id:files-sheet", { state: "gone" });
    expect(app.shows("id:new-input")).toBe(true);
    expect(grouped(opened)).toEqual([]);
    expect(opened.requests()).toEqual([]);
  });

  test("挑过之后误触返回先询问，继续编辑时勾选还在", async () => {
    const opened = await openWith(LINK, { before: host(PREVIEW) });
    const { app } = opened;
    await start(opened);
    await app.waitFor("id:files-confirm");
    await app.press("id:files-check-b.srt");
    app.onDialog(() => "继续编辑");
    await app.back();
    await app.waitUntil(() => app.dialogs().length === 1);
    await app.press("id:files-confirm");
    await sheetGone(opened);
    expect(grouped(opened)[0]?.items.map((item) => item.resolverItem)).toEqual(["1", "3"]);
  });

  test("空清单照常建任务", async () => {
    const opened = await openWith(LINK, { before: host({ ...PREVIEW, items: [] }) });
    await start(opened);
    await sheetGone(opened);
    expect(looked(opened).length).toBe(1);
    expect(opened.made()).toBe(1);
    expect(grouped(opened)).toEqual([]);
  });

  test("超时照常建任务", async () => {
    const { opened } = await startHeld();
    expect(opened.made()).toBe(0);
    await opened.app.clock!.runFor(90_000);
    await sheetGone(opened);
    expect(opened.made()).toBe(1);
    expect(grouped(opened)).toEqual([]);
  });

  test("改了链接后迟到的结果不生效", async () => {
    const { opened, release } = await startHeld();
    const { app } = opened;
    await app.clear("id:new-input");
    await app.paste("id:new-input", { text: "https://files.example/other.zip" });
    release();
    await settle(opened);
    expect(app.shows("id:files-sheet")).toBe(false);
    expect(opened.says("正在检测文件清单")).toBe(false);
    expect(opened.made()).toBe(0);
    expect(grouped(opened)).toEqual([]);
  });

  test("关了面板后迟到的结果不生效，并说明没有开始", async () => {
    const { opened, release } = await startHeld();
    await opened.app.back();
    await sheetGone(opened);
    await opened.until("已关闭，没有开始下载");
    release();
    await settle(opened);
    expect(opened.app.shows("id:files-sheet")).toBe(false);
    expect(opened.made()).toBe(0);
  });
});
