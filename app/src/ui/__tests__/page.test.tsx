import { type App, describe, expect, open, test } from "nsh/test";

const start = async (entry = "进入文件", platform: "android" | "ios" = "android") => {
  const app = await open("./fixtures/page.tsx", { platform, safeArea: { top: 24, right: 0, bottom: 24, left: 0 } });
  await app.press(entry);
  return app;
};

describe("Page 返回", () => {
  const WAYS: readonly [name: string, platform: "android" | "ios", leave: (app: App) => Promise<void>][] = [
    ["左上角的返回按钮", "android", (app) => app.press("role:button[返回]")],
    ["Android 系统返回", "android", (app) => app.back()],
    // 无头环境没有边缘滑动出栈的手势，`back` 走的是系统返回的同一个入口。
    ["iOS 侧滑返回", "ios", (app) => app.back()],
  ];
  for (const [name, platform, leave] of WAYS) {
    test(`${name}：没有改动就直接离开、不询问；有改动留在原页、询问一次`, async () => {
      const app = await start("进入表单", platform);
      await leave(app);
      await app.waitUntil(() => app.shows("进入表单"));
      expect(app.texts()).toContain("询问过 0 次");

      await app.press("进入表单");
      await app.press("填写");
      await leave(app);
      expect(app.shows("填写")).toBe(true);
      expect(app.texts()).toContain("询问过 1 次");
    });
  }
});

for (const platform of ["android", "ios"] as const) {
  describe(`Page 多选（${platform}）`, () => {
    test("系统返回先退出多选，再离开页面", async () => {
      const app = await start("进入文件", platform);
      await app.longPress("文件 甲");
      expect(app.shows("已选 1 项")).toBe(true);
      await app.back();
      expect(app.shows("已选 1 项")).toBe(false);
      expect(app.shows("文件 甲")).toBe(true);
      await app.back();
      await app.waitUntil(() => app.shows("进入文件"));
    });

    test("全选与取消全选切换，只在多选时有操作条", async () => {
      const app = await start("进入文件", platform);
      expect(app.shows("删除所选")).toBe(false);
      await app.longPress("文件 甲");
      expect(app.shows("删除所选")).toBe(true);
      // iOS 按系统习惯「完成」在右，Android 在左。
      const isDoneLast = app.layout("role:button[完成]")!.x > app.layout("role:button[全选]")!.x;
      expect(isDoneLast).toBe(platform === "ios");
      await app.press("role:button[全选]");
      expect(app.shows("已选 3 项")).toBe(true);
      await app.press("role:checkbox[乙]");
      expect(app.shows("已选 2 项")).toBe(true);
      await app.press("role:button[全选]");
      await app.press("role:button[取消全选]");
      expect(app.shows("已选 0 项")).toBe(true);
      await app.press("role:button[完成]");
      expect(app.shows("删除所选")).toBe(false);
    });
  });
}
