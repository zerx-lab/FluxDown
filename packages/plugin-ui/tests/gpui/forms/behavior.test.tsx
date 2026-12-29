import { type AccessibilityNode, type App, expect, open, test } from "nsh/test";

export const scenario = (view: string, dark = false) =>
  open("./app.tsx", {
    width: 560,
    height: 1100,
    platform: "macos",
    host: {
      params: { mode: "gpui", identity: "t@t", view, taskId: null, locale: "en", theme: { revision: 1, dark, tokens: {} }, closable: false, routes: [], privileged: false },
      handlers: { "fluxdown.toast": null },
    },
  });

test("checkbox, switch, toggle, radio, rating and label report to the script", async () => {
  const app = await scenario("controls");
  await app.press("label:Remember me");
  await app.waitFor("remember=true");
  await app.press("label:Remember me");
  await app.waitFor("remember=false");
  await expect(app.press("label:Locked")).rejects.toThrow("disabled");
  await app.press("label:Sync");
  await app.waitFor("sync=true");
  await app.press("label:Bold");
  await app.waitFor("bold=true");
  await app.press("label:Compact");
  await app.waitFor("density=1");
  await app.press("label:Solo");
  await app.waitFor("solo=true");
  await app.press("label:Star 4 of 5");
  await app.waitFor("stars=4");
  await app.press("label:Star 4 of 5");
  await app.waitFor("stars=3");
  expect(app.texts().join("")).toContain("••••••");
});

const swatchSelected = (app: App, color: string) => {
  const walk = (node: AccessibilityNode): boolean => (node.label === color && node.selected) || node.children.some(walk);
  return walk(app.accessibility()!);
};

test("labels ignore on_click and disabled, the press belongs to the ancestor", async () => {
  const app = await scenario("semantics");
  await app.press("text:Plain");
  await app.press("text:Dimmed");
  await app.waitFor("text:outer >> nth=2");
  expect(app.texts()).not.toContain("label");
});

test("a rating drops its clicked value once the script value changes", async () => {
  const app = await scenario("semantics");
  await app.press("label:Star 4 of 5");
  await app.waitFor("text:stars:4");
  await app.press("id:three");
  await app.press("id:two");
  // 原生 value 改回 2 后仍以 2 为准：再点第 4 颗是选中 4，不是回退到 3。
  await app.press("label:Star 4 of 5");
  await app.waitFor("text:stars:4 >> nth=1");
  expect(app.texts()).not.toContain("stars:3");
});

test("a calendar holding a range picks a start, then reports the pair", async () => {
  const app = await scenario("semantics");
  await app.press("text:10");
  await app.press("id:read");
  await app.waitFor('text:range:["2026-03-10",null]');
  expect(app.texts().filter((line) => line.startsWith("change:"))).toEqual([]);
  await app.press("text:12");
  await app.waitFor('text:change:["2026-03-10","2026-03-12"]');
});

test("a colour picker previews typed hex and commits it on return, label included in the trigger", async () => {
  const app = await scenario("semantics");
  await app.press("text:Accent color");
  await app.type("label:Hex color", "#ef4444");
  // 打完整也只是预览，不算选中。
  expect(swatchSelected(app, "#ef4444")).toBe(false);
  await app.clear("label:Hex color");
  await app.type("label:Hex color", "EF4444");
  await app.submit("label:Hex color");
  await app.waitFor("label:Hex color", { state: "gone" });
  await app.press("text:Accent color");
  await app.waitFor("label:Hex color");
  expect(swatchSelected(app, "#ef4444")).toBe(true);
});

test("number, otp, textarea and slider state events", async () => {
  const app = await scenario("fields");
  await app.press("label:Increase >> nth=0");
  await app.waitFor("text:qty:13");
  await expect(app.press("label:Increase >> nth=0")).rejects.toThrow("disabled");
  await app.press("text:+");
  await app.waitFor("text:step:increment");
  await app.type("label:OTP", "12");
  await app.waitFor("text:code:12");
  await app.type("label:OTP", "34");
  await app.waitFor("text:complete:1234");
  await app.type("label:notes", "a");
  await app.waitFor("notes-change");
  await app.type("label:notes", "\n");
  await app.waitFor("text:submit:false");
  // 无头运行的键盘只送到输入框，滑块用拖动验证。
  await app.drag("label:volume", { x: 60, y: 0 });
  await app.waitFor("text:volume-change:6");
  await app.waitFor("text:volume-release:6");
});

test("state changes reach the drawn control and survive a remount", async () => {
  const app = await scenario("remount");
  await expect(app.press("label:Increase")).rejects.toThrow("disabled");
  // 原生 `set_max` 自己触发重绘，脚本不必 `cx.notify()`。
  await app.press("id:raise");
  await app.press("label:Increase");
  await app.waitFor("text:qty:14");
  // 两个月并排翻一页：状态记当前最早那个月，重新挂载停在原处。
  await app.press("label:Next month");
  await app.press("id:read");
  await app.waitFor("text:month:2026-4");
  const titles = () => app.texts().filter((line) => /^(January|February|March|April|May|June)\s/.test(line));
  const before = titles();
  await app.press("id:hide");
  await app.press("id:hide");
  expect(titles()).toEqual(before);
});

test("calendar, date picker, time field and colour picker", async () => {
  const app = await scenario("pickers");
  await app.waitFor("Select a date");
  await app.press("text:shift");
  await app.waitFor('text:value:["2026-03-02",null] now:2026-4');
  expect(app.texts()).not.toContain("base-change");
  await app.press("label:Select a date");
  await app.waitFor("label:Next month >> nth=1");
});
