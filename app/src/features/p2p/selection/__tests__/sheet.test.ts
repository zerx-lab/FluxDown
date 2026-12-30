import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge/error";
import { sampleTask } from "../../../../bridge/fake/samples";
import { type BtFileDto, type FsListParams, type FsListResponse, METHOD, type SelectionRequestDto } from "../../../../shared/protocol";
import { folderSheetAt, openShell, type Shell, type ShellOptions } from "../../../../shell/__tests__/harness";

const RESOLVE = "daemon.selection.resolve";
const DELETE = "daemon.task.delete";
const CONFIRM = "id:selection-confirm";

const FILES: BtFileDto[] = [
  { index: 0, path: "剧集/E01.mkv", size: 1024 * 1024 },
  { index: 1, path: "剧集/E02.mkv", size: 2 * 1024 * 1024 },
  { index: 2, path: "剧集/E03.mkv", size: 3 * 1024 * 1024 },
  { index: 5, path: "说明.txt", size: 0 },
];

const request = (files: BtFileDto[] = FILES, patch: Partial<SelectionRequestDto> = {}): SelectionRequestDto => ({
  requestId: "bt-1",
  taskId: "bt-task",
  kind: { type: "bt", files, saveDir: "/storage/emulated/0/Download" },
  defaultChoice: { kind: "bt", indices: [] },
  deadlineUnixMs: Number.MAX_SAFE_INTEGER,
  ...patch,
});

async function openSheet(selection = request(), options: ShellOptions = {}): Promise<Shell> {
  const shell = await openShell(options);
  const core = shell.fake.core(options.currentId);
  core.daemon({ type: "taskChanged", data: sampleTask({ taskId: "bt-task", fileName: "剧集合集" }) });
  core.daemon({ type: "selectionPending", data: selection });
  await shell.app.waitFor("id:bt-files");
  return shell;
}

/** 点按这一行的勾选区。 */
async function pressRow({ app }: Shell, name: string): Promise<void> {
  const area = app.layout("id:bt-sweep")!;
  const box = app.layout(`id:bt-check-${name}`)!;
  await app.press("id:bt-sweep", { position: { x: area.width / 2, y: box.y + box.height / 2 - area.y } });
}

const answers = ({ fake }: Shell) => fake.argsOf<{ outcome: Record<string, unknown> }>(RESOLVE).map(({ outcome }) => outcome);

describe("BT 文件选择", () => {
  test("主按钮写结果，提交原始下标；没改过的名称与目录不下发", async () => {
    const shell = await openSheet();
    const { app, says } = shell;
    expect(says("下载 4 个文件")).toBe(true);
    await pressRow(shell, "E02.mkv");
    expect(says("下载 3 个文件（4.0\u00a0MB）")).toBe(true);
    await app.press(CONFIRM);
    expect(answers(shell)).toEqual([{ kind: "bt", indices: [0, 2, 5] }]);
    await app.waitFor("id:bt-files", { state: "gone" });
  });

  test("一个都没选时不能提交", async () => {
    const { app } = await openSheet();
    await app.press("id:bt-scope");
    expect(app.enabled(CONFIRM)).toBe(false);
  });

  test("沿左侧划过连选，划到的行都变成同一状态", async () => {
    const files = Array.from({ length: 30 }, (_, index) => ({ index, path: `f${String(index).padStart(2, "0")}.bin`, size: 1 }));
    const shell = await openSheet(request(files));
    const { app } = shell;
    // 拖动从划选区正中开始，向下三行。
    const height = app.layout("id:bt-check-f01.bin")!.y - app.layout("id:bt-check-f00.bin")!.y;
    await app.drag("id:bt-sweep", { y: height * 3 });
    await app.press(CONFIRM);
    const [answer] = answers(shell) as { indices: number[] }[];
    const kept = new Set(answer!.indices);
    const dropped = files.map(({ index }) => index).filter((index) => !kept.has(index));
    expect(dropped.length).toBe(4);
    expect(dropped[3]! - dropped[0]!).toBe(3);
  });

  test("筛选不丢已勾选的文件，全选只作用于匹配项", async () => {
    const shell = await openSheet();
    const { app, says } = shell;
    await app.press("id:bt-category-video");
    expect(says("说明.txt")).toBe(false);
    await app.press("id:bt-scope");
    await app.press(CONFIRM);
    expect(answers(shell)).toEqual([{ kind: "bt", indices: [5] }]);
  });

  test("改名称与保存目录", async () => {
    const shell = await openSheet(request(), {
      before: folderSheetAt("/storage/emulated/0/Movies"),
    });
    const { app } = shell;
    await app.press("id:bt-details");
    await app.clear("id:bt-name");
    await app.type("id:bt-name", "新名字");
    await app.press("id:bt-save-dir");
    await app.press("id:folder-choose");
    await shell.until("内部存储 › Movies");
    // 返回只退回文件列表，不关面板。
    await app.back();
    await app.press(CONFIRM);
    expect(answers(shell)).toEqual([
      { kind: "bt", indices: [0, 1, 2, 5], saveDir: "/storage/emulated/0/Movies", customName: "新名字" },
    ]);
  });

  test("别的主机：在它的目录里逐级选，返回一次只退一层", async () => {
    const root = "/volume1/downloads";
    const list = ({ path = root }: FsListParams): FsListResponse => ({
      path,
      parent: "/volume1",
      dirs: path === root ? [{ name: "电影", path: `${root}/电影` }] : [],
      denied: false,
    });
    const shell = await openSheet(request(FILES, { kind: { type: "bt", files: FILES, saveDir: root } }), {
      currentId: "nas",
      before: (fake) => fake.core("nas").respond(METHOD.DAEMON_FS_LIST, (params) => list((params ?? {}) as FsListParams)),
    });
    const { app } = shell;
    await app.press("id:bt-details");
    await app.press("id:bt-save-dir");
    await app.waitFor("text:电影");
    await app.back();
    await app.waitFor("id:folder-sheet", { state: "gone" });
    expect(app.shows("id:bt-save-dir")).toBe(true);

    await app.press("id:bt-save-dir");
    await app.waitFor("text:电影");
    await app.press("text:电影");
    await shell.until("没有子目录");
    await app.press("id:folder-choose");
    await app.waitFor("id:folder-sheet", { state: "gone" });
    await app.back();
    await app.press(CONFIRM);
    expect(answers(shell)).toEqual([{ kind: "bt", indices: [0, 1, 2, 5], saveDir: `${root}/电影` }]);
  });

  test("取消先确认，再连同数据删除任务，不答复请求", async () => {
    const shell = await openSheet();
    const { app, fake } = shell;
    await app.press("id:selection-cancel");
    expect(fake.argsOf(DELETE)).toEqual([]);
    app.onDialog(() => "删除任务");
    await app.press("id:selection-cancel");
    await app.waitUntil(() => fake.argsOf(DELETE).length > 0);
    expect(fake.argsOf(DELETE)).toEqual([{ taskId: "bt-task", deleteFiles: true }]);
    expect(answers(shell)).toEqual([]);
  });

  test("取消时任务已在别处删除，不说文件也删了", async () => {
    const { app, fake, says } = await openSheet();
    fake.fail(DELETE, new BridgeError("notFound", "no task"));
    app.onDialog(() => "删除任务");
    await app.press("id:selection-cancel");
    await app.waitUntil(() => fake.argsOf(DELETE).length > 0);
    fake.core().daemon({ type: "selectionResolved", data: { requestId: "bt-1" } });
    await app.waitFor("id:bt-files", { state: "gone" });
    await app.wait(400);
    expect(says("已删除任务和文件")).toBe(false);
  });

  test("提交途中再按不重复；别处已答复时面板关闭并说明", async () => {
    const shell = await openSheet();
    const { app, fake } = shell;
    fake.fail(RESOLVE, new BridgeError("conflict", "resolved"));
    await app.press(CONFIRM);
    expect(app.enabled(CONFIRM)).toBe(false);
    fake.core().daemon({ type: "selectionResolved", data: { requestId: "bt-1" } });
    await app.waitFor("id:bt-files", { state: "gone" });
    await shell.until("已在其他设备上完成选择");
    expect(answers(shell).length).toBe(1);
  });

  test("失败写在面板里，可以重试；断线时不能提交", async () => {
    const shell = await openSheet();
    const { app, fake } = shell;
    fake.fail(RESOLVE, new BridgeError("invalidArgument", "bad folder"));
    await app.press(CONFIRM);
    await shell.until("这项内容没有被接受");
    expect(shell.says("bad folder")).toBe(false);
    expect(app.enabled(CONFIRM)).toBe(true);
    fake.core().disconnect();
    await app.waitUntil(() => !app.enabled(CONFIRM));
  });

  test("2 万个文件：打开、展开、连选", async () => {
    const files = Array.from({ length: 20_000 }, (_, index) => ({ index, path: `合集/${index % 20}/第 ${index} 集.mkv`, size: 1000 }));
    const { app, says, until } = await openSheet(request(files));
    expect(says("下载 20000 个文件")).toBe(true);
    await app.press("text:0");
    await until("第 0 集.mkv");
    const height = app.layout("id:bt-check-第 20 集.mkv")!.y - app.layout("id:bt-check-第 0 集.mkv")!.y;
    await app.drag("id:bt-sweep", { y: height * 2 });
    await until("下载 19997 个文件");
  });
});

describe("种子导入", () => {
  test("逐个说明失败，成功的保留", async () => {
    const submitted: unknown[] = [];
    const { app, says, until } = await openShell({
      before: (host) => {
        host.handlers["files.pickTorrents"] = () =>
          Promise.resolve({
            files: [
              { token: "a", name: "a.torrent", size: 10 },
              { token: "b", name: "b.torrent", size: 0 },
            ],
          });
        host.handlers["files.submitTorrents"] = (args) => {
          submitted.push(args);
          return Promise.resolve({ created: ["t-a"], failed: [{ name: "b.torrent", code: "ioError", message: "EIO" }] });
        };
      },
    });
    await app.press("导入种子");
    await until("挑选 2，创建 1，失败 b.torrent=无法读取「b.torrent」。");
    expect(submitted).toEqual([
      { sessionId: "s1", tokens: ["a", "b"], saveDir: "/d", queueId: "main", startPaused: true },
    ]);
    expect(says("磁力链接、eD2K 链接、无")).toBe(true);
  });

  test("取消挑选不建任务", async () => {
    const { app, fake, until } = await openShell({
      before: (host) => host.fail("files.pickTorrents", new BridgeError("cancelled", "cancelled")),
    });
    await app.press("导入种子");
    await until("挑选 0，创建 0");
    expect(fake.argsOf("files.submitTorrents")).toEqual([]);
  });
});
