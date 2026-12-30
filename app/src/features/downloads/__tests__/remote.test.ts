// 下发到其他设备的任务：删除时写明那台设备上会怎样，设备收不到命令时不能暂停与继续。
import { describe, expect, test } from "nsh/test";
import type { AgentSnapshot, RemoteCommandParams, RemoteTaskDto, TaskDto } from "../../../shared/protocol";
import { CONNECTED, cloudDevice, linked, remoteTask } from "../../pairing/__tests__/harness";
import { numbered, openDownloads, openMenu, pick, type Screen, setTasks } from "./harness";

const COMMAND = "agent.remote.command";
const FILES = "删除任务和文件";
const RECORD = "删除记录";
const AWAY = "「书房电脑」离线，上线后再操作。";

const paused = (id: string, patch: Partial<RemoteTaskDto> = {}): RemoteTaskDto => remoteTask(id, { status: "paused", ...patch });

/** 「办公室电脑」在线，「书房电脑」离线；设备照命令改变任务。 */
function openRemote(agent: Partial<AgentSnapshot>, local: TaskDto[] = []): Promise<Screen> {
  return openDownloads({
    before: (core) => {
      setTasks(core, local);
      core.replace({
        ...core.snapshot,
        cloudConnection: CONNECTED,
        cloudDevices: [cloudDevice(), cloudDevice({ id: "row-study", deviceId: "study", name: "书房电脑", isOnline: false })],
        ...agent,
      });
      core.respond(COMMAND, (params) => {
        const { taskId, action } = params as RemoteCommandParams;
        const others = core.snapshot.remoteTasks.filter(({ id }) => id !== taskId);
        const task = core.snapshot.remoteTasks.find(({ id }) => id === taskId)!;
        core.push({
          type: "remoteTasksChanged",
          data: action === "delete" ? others : [...others, { ...task, status: action === "pause" ? "paused" : "downloading" }],
        });
        return { ok: true };
      });
    },
  });
}

/** 已发出的命令，按任务排序。 */
const commands = ({ fake }: Screen) =>
  fake
    .argsOf<RemoteCommandParams>(COMMAND)
    .map(({ taskId, action, deleteFiles = false }) => ({ taskId, action, deleteFiles }))
    .sort((a, b) => a.taskId.localeCompare(b.taskId));

async function askToDelete(screen: Screen, key: string): Promise<void> {
  await openMenu(screen, `id:row-${key}`);
  await screen.app.press("删除");
  await screen.app.waitFor("id:delete-tasks");
}

describe("删除", () => {
  test("设备在线、任务没结束：写明哪台设备，可以连文件一起删", async () => {
    const screen = await openRemote({ remoteTasks: [paused("a")] });
    await askToDelete(screen, "r:a");
    expect(screen.says("将从办公室电脑上删除。")).toBe(true);
    await screen.app.press(FILES);
    await screen.app.waitFor("id:row-r:a", { state: "gone" });
    expect(commands(screen)).toEqual([{ taskId: "a", action: "delete", deleteFiles: true }]);
  });

  test("设备离线：只能删除记录，写明下载完的文件会保留", async () => {
    const screen = await openRemote({ remoteTasks: [paused("a", { toDevice: "study" })] });
    await askToDelete(screen, "r:a");
    expect(screen.says("命令现在送不到「书房电脑」")).toBe(true);
    expect(screen.says("已下载完的文件会保留")).toBe(true);
    expect(screen.app.shows(FILES)).toBe(false);
    await screen.app.press(RECORD);
    await screen.app.waitFor("id:row-r:a", { state: "gone" });
    expect(commands(screen)).toEqual([{ taskId: "a", action: "delete", deleteFiles: false }]);
  });

  test("任务已完成：设备在线也只能删除记录，文件留在那台设备上", async () => {
    const screen = await openRemote({ remoteTasks: [remoteTask("a", { status: "completed" })] });
    await askToDelete(screen, "r:a");
    expect(screen.says("只删除这里的记录，「办公室电脑」上的文件会保留。")).toBe(true);
    expect(screen.app.shows(FILES)).toBe(false);
    await screen.app.press(RECORD);
    await screen.app.waitFor("id:row-r:a", { state: "gone" });
    expect(commands(screen)).toEqual([{ taskId: "a", action: "delete", deleteFiles: false }]);
  });

  test("混选：写全涉及的设备与只删记录的原因，文件只从收得到的设备上删", async () => {
    const remoteTasks = [paused("live"), remoteTask("done", { status: "completed" }), paused("away", { toDevice: "study" })];
    const screen = await openRemote({ remoteTasks }, [numbered(0)]);
    await pick(screen, "l:n-0", "r:live", "r:done", "r:away");
    await screen.app.press("id:picked-delete");
    await screen.until("删除 4 个任务？");
    expect(screen.says("将从本机 · 办公室电脑上删除。")).toBe(true);
    expect(screen.says("2 个只能删除这里的记录，已下载完的文件会留在设备上：")).toBe(true);
    expect(screen.says("「办公室电脑」上的任务已结束（1 个）")).toBe(true);
    expect(screen.says("命令送不到「书房电脑」（1 个）")).toBe(true);
    expect(screen.says("除上面 2 个以外，已下载的文件会一起删除，无法恢复。")).toBe(true);
    await screen.app.press(FILES);
    await screen.app.waitFor("id:picked-actions", { state: "gone" });
    expect(screen.fake.argsOf("daemon.task.deleteMany")).toEqual([{ taskIds: ["n-0"], deleteFiles: true }]);
    expect(commands(screen)).toEqual([
      { taskId: "away", action: "delete", deleteFiles: false },
      { taskId: "done", action: "delete", deleteFiles: false },
      { taskId: "live", action: "delete", deleteFiles: true },
    ]);
  });

  test("面板开着时下载完了：不再提供删除文件", async () => {
    const screen = await openRemote({ remoteTasks: [paused("a")] });
    await askToDelete(screen, "r:a");
    expect(screen.app.shows(FILES)).toBe(true);
    screen.core.push({ type: "remoteTasksChanged", data: [remoteTask("a", { status: "completed" })] });
    await screen.app.waitFor(FILES, { state: "gone" });
    expect(screen.says("只删除这里的记录，「办公室电脑」上的文件会保留。")).toBe(true);
  });

  test("不知道设备在不在线：两种做法都给，写明离线时文件会保留", async () => {
    const screen = await openRemote({ cloudConnection: { ...CONNECTED, state: "disconnected" }, remoteTasks: [paused("a")] });
    await askToDelete(screen, "r:a");
    expect(screen.app.shows(FILES)).toBe(true);
    expect(screen.says("不确定「办公室电脑」现在是否在线。它离线时只删除这里的记录，已下载完的文件会保留。")).toBe(true);
  });
});

test("收不到新进度的下载写成最后回报的状态，不写断开前的速度", async () => {
  const moving = (id: string, toDevice: string) => remoteTask(id, { toDevice, status: "downloading", speed: 2 * 1024 * 1024 });
  const screen = await openRemote({ remoteTasks: [moving("near", "pc"), moving("away", "study")] });
  await screen.until("办公室电脑 · 下载中 · 400 / 1000\u00a0B · 2.0\u00a0MB/s");
  expect(screen.says("书房电脑 · 最后回报：下载中 · 400 / 1000\u00a0B")).toBe(true);
  expect(screen.app.texts().filter((text) => text.includes("MB/s")).length).toBe(1);
});

describe("暂停与继续", () => {
  test("设备离线：按钮停用，菜单与滑动写明原因，不发命令", async () => {
    const screen = await openRemote({ remoteTasks: [paused("a", { toDevice: "study" })] });
    const { app } = screen;
    await app.waitFor("id:main-r:a");
    expect(app.enabled("id:main-r:a")).toBe(false);
    expect(await openMenu(screen, "id:row-r:a")).toContain(AWAY);
    await app.back();
    await app.waitFor("选择", { state: "gone" });
    await app.drag("id:row-r:a", { x: 160 }, { hold: 200 });
    await screen.until(AWAY);
    expect(commands(screen)).toEqual([]);
  });

  test("设备只在局域网里在线、没连上账号：同样停用，不说成离线", async () => {
    const screen = await openRemote({
      cloudDevices: [cloudDevice({ isOnline: false })],
      linkedDevices: [linked({ cloudDeviceId: "pc" })],
      remoteTasks: [paused("a")],
    });
    await screen.app.waitFor("id:main-r:a");
    expect(screen.app.enabled("id:main-r:a")).toBe(false);
    expect(await openMenu(screen, "id:row-r:a")).toContain("「办公室电脑」只在局域网里在线，没有连上账号，收不到命令。");
  });

  test("多选：先排除离线设备的，说明跳过几个，它们仍然选中", async () => {
    const screen = await openRemote({ remoteTasks: [paused("near"), paused("away", { toDevice: "study" })] });
    await pick(screen, "r:near", "r:away");
    await screen.app.press("id:picked-resume");
    await screen.until(`已继续 1 个任务，跳过 1 个：${AWAY}`);
    expect(commands(screen)).toEqual([{ taskId: "near", action: "resume", deleteFiles: false }]);
    await screen.until("已选 1 项");
  });

  test("多选的设备都离线：操作条上停用并写出原因", async () => {
    const screen = await openRemote({ remoteTasks: [paused("a", { toDevice: "study" }), paused("b", { toDevice: "study" })] });
    await pick(screen, "r:a", "r:b");
    expect(screen.app.enabled("id:picked-resume")).toBe(false);
    expect(screen.says(AWAY)).toBe(true);
  });
});
