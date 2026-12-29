// 种子任务的面板：改过的内容离开前先问，关掉之后才知道的结果另行说明，保存只发给打开时的那台主机。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import { METHOD } from "../../../shared/protocol";
import type { Screen, StartOptions } from "../../group/__tests__/harness";
import { recordQuestions } from "../../task/__tests__/harness";
import { downloading, openSection, patchTask } from "./harness";

const OK = { ok: true };
const LIMITS = METHOD.DAEMON_TASK_SET_BT_LIMITS;
const SEED_LIMITS = METHOD.DAEMON_TASK_SET_SEED_LIMITS;
const RENAME = METHOD.DAEMON_TASK_RENAME_BT_FILE;
const FILES = METHOD.DAEMON_TASK_BT_FILES;

interface Panel {
  /** 提示里怎样称呼这一项。 */
  what: string;
  section: string;
  /** 从分段里依次点这些打开面板。 */
  path: string[];
  field: string;
  typed: string;
  save: string;
  call: string;
}

const limit = { field: "id:limit-input", typed: "2", save: "id:limit-save", call: LIMITS };
const RENAME_PANEL: Panel = {
  what: "重命名文件",
  section: "文件",
  path: ["text:a.iso", "text:重命名…"],
  field: "id:bt-rename-input",
  typed: "disc/c.iso",
  save: "id:bt-rename-save",
  call: RENAME,
};
const PANELS: Panel[] = [
  { ...limit, what: "下载限速", section: "文件", path: ["text:下载限速"] },
  { ...limit, what: "上传限速", section: "做种", path: ["text:上传限速"] },
  {
    what: "停止做种的条件",
    section: "做种",
    path: ["id:seed-ratioLimitMilli"],
    field: "id:seed-limit-value",
    typed: "2.5",
    save: "id:seed-limit-save",
    call: SEED_LIMITS,
  },
  RENAME_PANEL,
];

/** 还在下载的种子，分享率到 3 时停止做种；改名会真的改掉文件表。 */
function prepare(core: FakeCore): void {
  let path = "disc/a.iso";
  patchTask(core, { ...downloading, seedRatioLimitMilli: 3000 });
  core.respond(FILES, () => ({ editable: true, files: [{ index: 0, path, size: 2048, downloaded: 0, priority: 1 }] }));
  core.respond(RENAME, (params) => {
    path = (params as { path: string }).path;
    return OK;
  });
  core.respond(LIMITS, () => OK);
  core.respond(SEED_LIMITS, () => OK);
}

async function openPanel({ app }: Screen, { path, field }: Panel): Promise<void> {
  for (const step of path) {
    await app.waitFor(step);
    await app.press(step);
  }
  await app.waitFor(field);
}

async function fill({ app }: Screen, { field, typed }: Panel): Promise<void> {
  await app.clear(field);
  await app.type(field, typed);
}

const start = (panel: Panel, options?: StartOptions) => openSection(panel.section, prepare, options);

describe("离开面板", () => {
  for (const panel of PANELS) {
    const { what, field, save, call } = panel;

    test(`${what}：没改直接关，改过先问`, async () => {
      const screen = await start(panel);
      const { app } = screen;
      const { asked, answer } = recordQuestions(screen);
      await openPanel(screen, panel);
      await app.back();
      await app.waitFor(field, { state: "gone" });
      expect(asked).toEqual([]);

      await openPanel(screen, panel);
      await fill(screen, panel);
      const content = app.value(field);
      await app.back();
      await app.waitUntil(() => asked.length === 1);
      expect(asked).toEqual([`离开后，「${what}」里填写的内容不会保留。`]);
      expect(app.value(field)).toBe(content);

      answer("放弃");
      await app.back();
      await app.waitFor(field, { state: "gone" });
    });

    test(`${what}：保存途中关掉不问，没有成功时用提示条说明`, async () => {
      const screen = await start(panel, { clock: {} });
      const { app, fake, until } = screen;
      const { asked } = recordQuestions(screen);
      await openPanel(screen, panel);
      await fill(screen, panel);
      const release = fake.hold(call);
      await app.press(save);
      await app.waitUntil(() => fake.argsOf(call).length === 1);
      fake.fail(call, new BridgeError("unavailable", "connection closed"));
      // 停在退场途中：面板还看得见，但里面的说明已经来不及读。
      app.clock!.pause();
      await app.back();
      release();
      await app.wait(100);
      expect(app.shows(field)).toBe(true);
      app.clock!.resume();
      await until(`的「${what}」：与「本机」的连接中断，不确定有没有生效。`);
      expect(asked).toEqual([]);
    });
  }
});

describe("保存", () => {
  for (const panel of PANELS) {
    test(`${panel.what}：没有成功时原因写在面板里，输入不丢，可以再试`, async () => {
      const screen = await start(panel);
      const { app, fake, until } = screen;
      await openPanel(screen, panel);
      await fill(screen, panel);
      const content = app.value(panel.field);
      fake.fail(panel.call, new BridgeError("unavailable", "connection closed"));
      await app.press(panel.save);
      await until("不确定有没有生效");
      expect(app.value(panel.field)).toBe(content);
      await app.press(panel.save);
      await app.waitFor(panel.field, { state: "gone" });
      expect(fake.argsOf(panel.call)).toHaveLength(2);
    });
  }

  test("上传限速在别处改过：先问，选「用我的」才覆盖", async () => {
    const panel = PANELS[1]!;
    const screen = await start(panel);
    const { app, core, fake } = screen;
    await openPanel(screen, panel);
    await fill(screen, panel);
    patchTask(core, { seedUploadLimitBps: 4096 });
    await app.press(panel.save);
    await app.waitFor("id:limit-mine");
    expect(fake.argsOf(LIMITS)).toEqual([]);
    await app.press("id:limit-mine");
    await app.waitFor(panel.field, { state: "gone" });
    expect(fake.argsOf(LIMITS)).toEqual([{ taskId: "t-seed", uploadLimitBps: 2048 }]);
  });

  test("保存停止条件途中换了主机：仍写到原来那台", async () => {
    const written: string[] = [];
    const panel = PANELS[2]!;
    const screen = await openSection(panel.section, (core, fake) => {
      prepare(core);
      for (const id of ["local", "nas"]) {
        fake.core(id).respond(SEED_LIMITS, () => {
          written.push(id);
          return OK;
        });
      }
    });
    const { app, fake, until } = screen;
    const { asked } = recordQuestions(screen);
    await openPanel(screen, panel);
    await fill(screen, panel);
    const release = fake.hold(METHOD.DAEMON_TASK_GET);
    // 新主机已成为当前主机、旧会话还没关闭：这时读到的值要写回同一台。
    fake.hold("hosts.setCurrent");
    await app.press(panel.save);
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_GET).length === 1);
    await app.host.send("test.switchHost", "nas");
    await app.waitFor(panel.field, { state: "gone" });
    release();
    await app.waitUntil(() => written.length > 0);
    expect(asked).toEqual([]);
    expect(written).toEqual(["local"]);
  });

  test("文件改名后列表立即更新，不等下一轮", async () => {
    const screen = await start(RENAME_PANEL, { clock: {} });
    const { app, fake, until } = screen;
    await openPanel(screen, RENAME_PANEL);
    await fill(screen, RENAME_PANEL);
    app.clock!.pause();
    await app.press(RENAME_PANEL.save);
    await until("c.iso");
    expect(fake.argsOf(RENAME)).toEqual([{ taskId: "t-seed", index: 0, path: "disc/c.iso" }]);
  });
});
