import { describe, expect, open, test } from "nsh/test";

describe("按钮", () => {
  test("iOS 的浮动操作区里没有实底，内容里仍是实底胶囊", async () => {
    const app = await open("./fixtures/controls.tsx", { platform: "ios" });
    expect(app.viewStyle("id:solid")?.backgroundColor).toBe("#2563ebff");
    expect(app.viewStyle("id:glass-primary")?.backgroundColor ?? null).toBeNull();
    await app.press("id:glass-primary");
    expect(app.texts()).toContain("glass");
  });

  test("Android 没有玻璃材质的系统上，浮动的主按钮是实底，按得到", async () => {
    const app = await open("./fixtures/controls.tsx", { platform: "android" });
    expect(app.viewStyle("id:glass-primary")?.backgroundColor).toBe("#2563ebff");
    await app.press("id:glass-primary");
    expect(app.texts()).toContain("glass");
  });
});
