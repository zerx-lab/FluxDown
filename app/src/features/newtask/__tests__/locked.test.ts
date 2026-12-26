// 提交期间改去处与选项不影响这一次，所以都停用；已经打开的面板也一样。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import { METHOD } from "../../../shared/protocol";
import { LINK, type Opened, openNewTask, openSheet, openWith, settle, sheetGone } from "./harness";

/** 点「粘贴并下载」后剪贴板先不回答，趁这时打开 `row` 的面板；剪贴板回答之后才开始提交。 */
async function submitBehind(row: string, inOptions: boolean): Promise<{ opened: Opened; release: () => void }> {
  let answer = (): void => {};
  const opened = await openNewTask({
    before: (fake) => {
      // 类型库是 ES2023，没有 `Promise.withResolvers`。
      fake.handlers["clipboard.read"] = () => new Promise((resolve) => (answer = () => resolve({ text: LINK })));
    },
  });
  const { app, fake } = opened;
  await openSheet(opened);
  await app.press("role:button[粘贴并下载]");
  if (inOptions) {
    await app.type("id:new-input", LINK);
    await settle(opened);
    await app.press("id:new-options");
  }
  await app.press(row);
  const release = fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
  answer();
  await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_CREATE_MANY).length === 1);
  return { opened, release };
}

describe("提交期间", () => {
  test("去处与更多选项都停用，没有成功时恢复", async () => {
    const opened = await openWith(LINK);
    const { app, fake } = opened;
    await app.press("id:new-options");
    await app.type("id:new-user", "me");
    const controls = [
      "new-destination", "new-location", "new-placement", "new-threads", "new-start", "new-proxy", "new-agent", "new-insecure",
      "new-limit", "new-referrer", "new-cookies", "new-headers", "new-checksum", "new-user", "new-password", "new-save-auth",
    ];
    const enabled = () => controls.filter((id) => app.enabled(`id:${id}`));
    expect(enabled()).toEqual(controls);

    fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("conflict", "refused"));
    const release = fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await app.press("id:new-start-button");
    expect(enabled()).toEqual([]);
    release();
    await app.waitUntil(() => enabled().length === controls.length);
  });

  for (const [name, row, choices, inOptions] of [
    ["保存位置", "id:new-location", ["id:location-default", "id:location-browse"], false],
    ["分类与队列", "id:new-placement", ["id:queue-main"], false],
    ["线程数", "id:new-threads", ["id:new-threads-sheet >> role:radio >> nth=0"], true],
  ] as const) {
    test(`已经打开的面板也停用：${name}`, async () => {
      const { opened, release } = await submitBehind(row, inOptions);
      for (const choice of choices) expect([choice, opened.app.enabled(choice)]).toEqual([choice, false]);
      release();
      await sheetGone(opened);
    });
  }

  test("选计划时间的面板收起，之后不会自己再打开", async () => {
    const { opened, release } = await submitBehind("id:new-start", true);
    await opened.app.waitFor("id:task-schedule-sheet", { state: "gone" });
    release();
    await sheetGone(opened);
  });
});
