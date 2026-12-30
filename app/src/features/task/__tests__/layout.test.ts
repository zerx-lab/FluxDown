import { describe, expect, test } from "nsh/test";
import { METHOD, TASK_STATUS } from "../../../shared/protocol";
import { change, openTask, overflowing, PROPERTIES } from "./harness";

const WINDOWS = [
  { name: "小屏", width: 320, height: 480, fontScale: 1 },
  { name: "小屏大字号", width: 320, height: 640, fontScale: 1.6 },
  { name: "手机大字号", width: 390, height: 844, fontScale: 1.6 },
  { name: "平板右栏", width: 840, height: 900, fontScale: 1 },
] as const;

const LONG = `${"2026 年第四季度运营数据与原始日志备份_final-v2 ".repeat(6)}.tar.zst`;
test("从准备到开始下载、再到取得大小，主按钮不移位", async () => {
  const unknown = { status: TASK_STATUS.preparing, downloadedBytes: 0, totalBytes: 0 };
  const { app, core, until } = await openTask("t-iso", (host) => change(host, "t-iso", unknown), { width: 390, height: 844, clock: {} });
  const top = app.layout("id:task-main-action")?.y;
  for (const totalBytes of [0, 1024 ** 3]) {
    core.daemon(core.progress("t-iso", { status: TASK_STATUS.downloading, downloadedBytes: 1024, totalBytes, speed: 2048 }));
    await until("下载中");
    await app.wait(500);
    expect(app.layout("id:task-main-action")?.y).toBe(top);
  }
});

test("原位编辑时键盘弹出：操作区让开，编辑区连同「保存」都看得见；收起后操作区回来", async () => {
  const { app } = await openTask("t-paused", undefined, { width: 390, height: 844, clock: {} });
  for (const key of ["limit", "tags"]) {
    await app.press(`id:task-${key}`);
    await app.type(`id:task-${key}-input`, "2");
    await app.setKeyboardHeight(336);
    await app.wait(600);
    expect(app.shows("id:task-main-action")).toBe(false);
    const save = app.layout(`id:task-${key}-editor-save`);
    expect(save !== null && save.y + save.height <= 844 - 336).toBe(true);
    await app.setKeyboardHeight(0);
    await app.wait(600);
    expect(app.shows("id:task-main-action")).toBe(true);
    await app.press("role:button[取消]");
    await app.waitFor(`id:task-${key}-editor`, { state: "gone" });
  }
});

test("用外接键盘原位编辑：没有软键盘时操作区也让开，「保存」看得见；取消后回来", async () => {
  const { app } = await openTask("t-paused", undefined, { width: 390, height: 700, clock: {} });
  for (const key of ["limit", "tags"]) {
    await app.press(`id:task-${key}`);
    await app.type(`id:task-${key}-input`, "2");
    await app.wait(1000);
    expect(app.shows("id:task-main-action")).toBe(false);
    const save = app.layout(`id:task-${key}-editor-save`);
    expect(save !== null && save.y + save.height <= 700).toBe(true);
    await app.press("role:button[取消]");
    await app.waitFor(`id:task-${key}-editor`, { state: "gone" });
    expect(app.shows("id:task-main-action")).toBe(true);
  }
});

const LONG_URL = `https://cdn.example.com/${"a1b2c3d4".repeat(40)}/file.bin?token=${"x".repeat(200)}`;
const PLANNED = { ...PROPERTIES, scheduledAt: 4_102_444_800 };

for (const { name, width, height, fontScale } of WINDOWS) {
  describe(`${name}：${width} × ${height}，字号 ${fontScale}`, () => {
    const open = { width, height, fontScale, clock: {} };

    test("失败、超长文件名与链接、有计划：展开请求头与换链接", async () => {
      const screen = await openTask(
        "t-failed",
        (core) => change(core, "t-failed", { fileName: LONG, url: LONG_URL, properties: PLANNED }),
        open,
      );
      const { app } = screen;
      expect(overflowing(screen, width)).toEqual([]);
      const box = app.layout("id:task-main-action");
      expect(box !== null && box.width >= 88 && box.height >= 44).toBe(true);
      await app.press("id:task-name-toggle");
      await app.press("role:button[修改请求头]");
      await app.waitFor("id:task-request-editor");
      expect(overflowing(screen, width)).toEqual([]);
      await app.press("role:button[更换链接]");
      await app.waitFor("id:task-link-editor");
      expect(overflowing(screen, width)).toEqual([]);
    });

    test("下载中：曲线、线程与逐段进度", async () => {
      const screen = await openTask("t-iso", undefined, open);
      const { app, core } = screen;
      core.advance(1000);
      await app.wait(1500);
      expect(overflowing(screen, width)).toEqual([]);
      await app.press("id:task-tab-connections");
      await app.press("id:task-segments");
      await app.press("id:task-threads");
      await app.waitFor("id:task-threads-editor");
      expect(overflowing(screen, width)).toEqual([]);
    });

    test("暂停前后主按钮不移位", async () => {
      const { app, core, until } = await openTask("t-iso", undefined, open);
      core.advance(1000);
      await app.wait(1500);
      const running = app.layout("id:task-main-action");
      await app.press("id:task-main-action");
      await until("已暂停");
      expect(app.layout("id:task-main-action")).toEqual(running);
    });

    test("速度很长或还没有数据时，暂停与继续也不移动主按钮", async () => {
      const { app, core, until } = await openTask("t-iso", undefined, open);
      const top = () => app.layout("id:task-main-action")?.y;
      for (const now of [{ speed: 1000 * 1024 * 1024 }, { downloadedBytes: 0, totalBytes: 0 }]) {
        core.daemon(core.progress("t-iso", { ...now, status: TASK_STATUS.downloading }));
        await until("下载中");
        await app.wait(500);
        const running = top();
        core.daemon(core.progress("t-iso", { status: TASK_STATUS.paused }));
        await until("已暂停");
        await app.wait(500);
        expect(top()).toBe(running);
      }
    });

    test("速度的位数变化时，主按钮不移位", async () => {
      const { app, core } = await openTask("t-iso", undefined, open);
      const topAt = async (megabytes: number) => {
        core.daemon(core.progress("t-iso", { speed: megabytes * 1024 * 1024, status: TASK_STATUS.downloading }));
        await app.wait(500);
        return app.layout("id:task-main-action")?.y;
      };
      const top = await topAt(9.9);
      expect([await topAt(10.5), await topAt(123.4)]).toEqual([top, top]);
    });

    test("已完成：核对结论与实际哈希", async () => {
      const screen = await openTask(
        "t-photo",
        (core) => core.respond(METHOD.DAEMON_TASK_HASH, () => ({ taskId: "t-photo", fileHash: `sha512=${"ab".repeat(64)}`, matches: null })),
        open,
      );
      const { app } = screen;
      await app.press("id:task-hash");
      await app.press("id:task-hash-run");
      await app.waitFor("id:task-hash-actual");
      expect(overflowing(screen, width)).toEqual([]);
    });
  });
}
