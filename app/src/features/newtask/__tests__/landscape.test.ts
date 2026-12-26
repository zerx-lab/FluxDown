import { describe, expect, test } from "nsh/test";
import { overflowing } from "../../task/__tests__/harness";
import { LINK, type Opened, openNewTask, openSheet, settle } from "./harness";

/** 手机横屏四种与最小竖屏；键盘高度取各自常见的值。 */
const WINDOWS = [
  { width: 640, height: 360, keyboard: 200 },
  { width: 667, height: 375, keyboard: 200 },
  { width: 800, height: 360, keyboard: 200 },
  { width: 891, height: 411, keyboard: 220 },
  { width: 320, height: 480, keyboard: 253 },
] as const;

/** 完整露在状态栏与 `bottom` 之间，返回它的位置。 */
function visible({ app }: Opened, selector: string, bottom: number) {
  const box = app.layout(selector);
  if (box === null) throw new Error(`没有显示 ${selector}`);
  expect(box.y).toBeGreaterThanOrEqual(24);
  expect(box.y + box.height).toBeLessThanOrEqual(bottom);
  return box;
}

for (const { width, height, keyboard } of WINDOWS) {
  describe(`${width} × ${height}`, () => {
    for (const [name, covered] of [["没有键盘", 0], ["键盘弹出", keyboard]] as const) {
      test(`${name}：输入框和主按钮都看得见，互不遮挡，粘贴后能直接开始`, async () => {
        const opened = await openNewTask({
          open: { width, height, safeArea: { top: 24, right: 0, bottom: 24, left: 0 } },
        });
        const { app } = opened;
        await openSheet(opened);
        await app.setKeyboardHeight(covered);
        await settle(opened);
        visible(opened, "id:new-input", height - covered);
        visible(opened, "id:new-paste-start", height - covered);

        await app.paste("id:new-input", { text: LINK });
        await settle(opened);
        const input = visible(opened, "id:new-input", height - covered);
        const start = visible(opened, "id:new-start-button", height - covered);
        expect(input.y + input.height <= start.y || input.x + input.width <= start.x).toBe(true);
        expect(overflowing(opened, width)).toEqual([]);
        await app.press("id:new-start-button");
        await app.waitUntil(() => opened.made() === 1);
      });
    }

    test("键盘弹出：输入框下面的说明也看得见", async () => {
      const opened = await openNewTask({ open: { width, height, safeArea: { top: 24, right: 0, bottom: 24, left: 0 } } });
      const { app } = opened;
      await openSheet(opened);
      await app.type("id:new-input", "x");
      await app.setKeyboardHeight(keyboard);
      await app.clear("id:new-input");
      await app.press("role:button[粘贴]");
      await settle(opened);
      visible(opened, "text:/剪贴板/", height - keyboard);
      visible(opened, "id:new-input", height - keyboard);
    });
  });
}
