// 控件按触屏与可用宽度调整；桌面（鼠标）保持紧凑尺寸。
import { expect, open, test } from "nsh/test";

test("手机上触控目标不低于 44，放不下的表格改为卡片", async () => {
  const app = await open("./app.tsx", { width: 360, platform: "android" });
  await app.waitFor("id:name-card");
  expect(app.layout("id:small")!.height).toBeGreaterThanOrEqual(44);
  expect(app.layout("id:check")!.width).toBeGreaterThanOrEqual(44);
  expect(app.layout("id:check")!.height).toBeGreaterThanOrEqual(44);
  expect(app.layout("删除")!.height).toBeGreaterThanOrEqual(44);
});

test("手机上按钮文字再长也不超出屏幕", async () => {
  const app = await open("./app.tsx", { width: 320, platform: "android" });
  await app.waitFor("id:long");
  const { x, width } = app.layout("id:long")!;
  expect(x).toBeGreaterThanOrEqual(16);
  expect(x + width).toBeLessThanOrEqual(304);
});

test("平板够宽时仍是表格", async () => {
  const app = await open("./app.tsx", { width: 768, platform: "ios" });
  await app.waitFor("id:name-row");
  expect(app.count("id:name-card")).toBe(0);
});

test("桌面尺寸不变，表格在窄窗口里放得下就不改版", async () => {
  const app = await open("./app.tsx", { width: 420, platform: "macos" });
  await app.waitFor("id:name-row");
  expect(app.layout("id:small")!.height).toBe(24);
});
