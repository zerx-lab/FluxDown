// 自绘的面板与页面（Android）里，键盘弹出后输入框和操作区放在哪里。
import { type App, describe, expect, open, test } from "nsh/test";

const SAFE = { top: 24, right: 0, bottom: 24, left: 0 };

/** 手机横屏四种、最小竖屏与小屏手机。键盘高度取各自常见的值。 */
const WINDOWS = [
  { width: 640, height: 360, keyboard: 200, fontScale: 1 },
  { width: 667, height: 375, keyboard: 200, fontScale: 1 },
  { width: 800, height: 360, keyboard: 200, fontScale: 1 },
  { width: 891, height: 411, keyboard: 220, fontScale: 1 },
  { width: 320, height: 480, keyboard: 253, fontScale: 1 },
  { width: 320, height: 640, keyboard: 253, fontScale: 1.6 },
] as const;

const KINDS = ["打开随内容的面板", "打开全高面板", "打开自带滚动的面板"] as const;

const frame = (app: App, selector: string) => {
  const box = app.layout(selector);
  if (box === null) throw new Error(`没有显示 ${selector}`);
  return { left: box.x, top: box.y, right: box.x + box.width, bottom: box.y + box.height };
};

/** 完整落在窗口可见的部分里，且没有压在主按钮上；主按钮此刻可以不显示。 */
function expectVisible(app: App, selector: string, button: string, limit: { width: number; bottom: number }) {
  const box = frame(app, selector);
  expect(box.top).toBeGreaterThanOrEqual(SAFE.top);
  expect(box.bottom).toBeLessThanOrEqual(limit.bottom);
  expect(box.right).toBeLessThanOrEqual(limit.width);
  if (!app.shows(button)) return;
  const primary = frame(app, button);
  expect(box.bottom <= primary.top || box.right <= primary.left).toBe(true);
}

for (const { width, height, keyboard, fontScale } of WINDOWS) {
  describe(`${width} × ${height}，字号 ${fontScale}`, () => {
    for (const kind of KINDS) {
      test(`${kind}：键盘弹出后，输入框连同标签与说明、主按钮都看得见`, async () => {
        const app = await open("./fixtures/typing.tsx", { platform: "android", width, height, fontScale, safeArea: SAFE, clock: {} });
        await app.press(kind);
        await app.waitFor("id:sheet");
        const last = app.layout("id:input-2") === null ? 0 : 2;
        for (const index of [last, 0]) {
          await app.type(`id:input-${index}`, "a");
          await app.setKeyboardHeight(keyboard);
          await app.clock!.runFor(600);
          expect(app.shows("id:primary")).toBe(true);
          expectVisible(app, `id:field-${index}`, "id:primary", { width, bottom: height - keyboard });
          const primary = frame(app, "id:primary");
          expect(primary.bottom).toBeLessThanOrEqual(height - keyboard);
          await app.setKeyboardHeight(0);
          await app.clock!.runFor(600);
        }
        // 键盘收起后标题回来，按钮仍在窗口里。
        expect(app.shows("role:button[关闭]")).toBe(true);
        expect(frame(app, "id:secondary").bottom).toBeLessThanOrEqual(height);
        await app.press("id:primary");
        expect(app.texts()).toContain("按了 连接");
      });
    }

    for (const [page, last] of [["进入输入页", 2], ["进入搜索页", 0]] as const) {
      test(`${page}：键盘弹出后输入框看得见，收起后标题与操作区回来`, async () => {
        const app = await open("./fixtures/page.tsx", { platform: "android", width, height, fontScale, safeArea: SAFE, clock: {} });
        await app.press(page);
        await app.clock!.runFor(600);
        const back = frame(app, "role:button[返回]");
        for (const index of new Set([last, 0])) {
          await app.type(`id:input-${index}`, "a");
          await app.setKeyboardHeight(keyboard);
          await app.clock!.runFor(600);
          expectVisible(app, `id:field-${index}`, "id:save", { width, bottom: height - keyboard });
        }
        await app.setKeyboardHeight(0);
        await app.clock!.runFor(600);
        expect(app.value("id:input-0")).toBe("a");
        if (last === 2) expect(frame(app, "id:save").bottom).toBeLessThanOrEqual(height);
        // 无头环境收起键盘不会让输入框失去焦点，标题栏仍可能随内容滚走；高窗口里一直都在。
        if (height > 480) expect(frame(app, "role:button[返回]")).toEqual(back);
      });
    }
  });
}

for (const [width, height, fontScale] of [[390, 844, 1], [320, 640, 2], [640, 360, 1]] as const) {
  for (const kind of ["打开长标题面板", "打开长标题列表"]) {
    test(`${kind}：${width} × ${height}，字号 ${fontScale}，标题再长也不挤掉内容与关闭按钮`, async () => {
      const app = await open("./fixtures/typing.tsx", { platform: "android", width, height, fontScale, safeArea: SAFE, clock: {} });
      await app.press(kind);
      await app.waitFor("id:sheet");
      await app.clock!.runFor(600);
      const close = frame(app, "role:button[关闭]");
      const primary = frame(app, "id:primary");
      expect(close.top).toBeGreaterThanOrEqual(SAFE.top);
      expect(close.bottom).toBeLessThanOrEqual(primary.top);
      expect(primary.bottom).toBeLessThanOrEqual(height);
      await app.press("id:primary");
      expect(app.texts()).toContain("按了 连接");
      await app.press("role:button[关闭]");
      await app.waitFor("id:sheet", { state: "gone" });
    });
  }
}

test("键盘弹出后仍放得下时，标题与操作区都不让位", async () => {
  const app = await open("./fixtures/page.tsx", { platform: "android", width: 390, height: 844, safeArea: SAFE, clock: {} });
  await app.press("进入输入页");
  await app.clock!.runFor(600);
  await app.type("id:input-2", "a");
  await app.setKeyboardHeight(336);
  await app.clock!.runFor(600);
  expect(frame(app, "role:button[返回]").top).toBeGreaterThanOrEqual(SAFE.top);
  const save = frame(app, "id:save");
  expect(save.bottom).toBeLessThanOrEqual(844 - 336);
  expect(frame(app, "id:field-2").bottom).toBeLessThanOrEqual(save.top);
});

// Android 10 及以下，页面上的键盘不单独报告，只把底部安全区变高。
describe("键盘算在底部安全区里", () => {
  for (const [width, height, keyboard] of [[390, 844, 336], [640, 360, 200], [320, 480, 253]] as const) {
    for (const [page, last] of [["进入输入页", 2], ["进入长输入页", 5], ["进入搜索页", 0]] as const) {
      test(`${width} × ${height}，${page}：输入框同样看得见，操作区紧贴键盘`, async () => {
        const safeArea = { ...SAFE, bottom: keyboard };
        const app = await open("./fixtures/page.tsx", { platform: "android", width, height, safeArea, clock: {} });
        await app.press(page);
        await app.clock!.runFor(600);
        for (const index of new Set([last, 0])) {
          await app.type(`id:input-${index}`, "a");
          await app.clock!.runFor(600);
          expectVisible(app, `id:field-${index}`, "id:save", { width, bottom: height - keyboard });
        }
        if (app.shows("id:save")) expect(frame(app, "id:save").bottom).toBe(height - keyboard - 12);
      });
    }
  }
});

test("键盘弹出与旋转都不重建内容：输入还在，焦点还在同一个框", async () => {
  const app = await open("./fixtures/typing.tsx", { platform: "android", width: 390, height: 844, safeArea: SAFE, clock: {} });
  await app.press("打开全高面板");
  await app.waitFor("id:sheet");
  await app.type("id:input-1", "k");
  await app.setKeyboardHeight(336);
  await app.setViewport(844, 390);
  await app.setKeyboardHeight(200);
  await app.clock!.runFor(600);
  await app.keyboard.press("e");
  expect(app.value("id:input-1")).toBe("ke");
});
