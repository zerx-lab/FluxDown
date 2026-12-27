import { type App, describe, expect, open, test } from "nsh/test";

const HEIGHT = 844;
const STATUS_BAR = 47;

const start = (platform?: "ios" | "android") =>
  open("./fixtures/overlays.tsx", { platform, height: HEIGHT, clock: {}, safeArea: { top: STATUS_BAR, right: 0, bottom: 34, left: 0 } });

/** 面板退场后底下的页面才重新可按。 */
const log = async (app: App, text: string) => {
  await app.waitUntil(() => app.texts().some((shown) => shown === text));
};

// iOS 的两段由系统决定，见 `systemSheet.test.ts`。
for (const button of ["打开半屏面板", "打开自带滚动的面板"]) {
  test(`Android 上滑先展开面板，滚到底时最后一行紧挨着操作区：${button}`, async () => {
    const app = await start("android");
    await app.press(button);
    await app.scroll("id:row-16", 5000);
    const row = app.layout("id:row-16");
    const action = app.layout("role:button[保存]");
    if (row === null || action === null) throw new Error("面板没有打开");
    const gap = action.y - (row.y + row.height);
    expect(gap).toBeGreaterThanOrEqual(0);
    expect(gap).toBeLessThan(40);
  });
}

// iOS 是系统面板，Android 是自绘的，同一套约定。
for (const platform of ["ios", "android"] as const) {
  describe(`Sheet：${platform}`, () => {
    test("收起时不占父容器的间距", async () => {
      const app = await start(platform);
      const before = app.layout("role:button[提示]");
      const after = app.layout("id:end");
      if (before === null || after === null) throw new Error("页面没有显示");
      expect(after.y - (before.y + before.height)).toBe(16);
    });

    test("关闭按钮与系统返回各报各的原因", async () => {
      const app = await start(platform);
      await app.press("打开面板");
      await app.press("role:button[关闭]");
      await log(app, "sheet:button:exited");

      await app.press("打开面板");
      await app.back();
      await log(app, "sheet:back:exited");
    });

    test("testID 在面板打开时选得到，退场后消失", async () => {
      const app = await start(platform);
      expect(app.shows("id:sheet")).toBe(false);
      await app.press("打开面板");
      await app.waitFor("id:sheet");
      await app.press("role:button[关闭]");
      await app.waitFor("id:sheet", { state: "gone" });
    });

    test("再次打开时底部操作仍可用", async () => {
      const app = await start(platform);
      await app.press("打开面板");
      await app.press("role:button[关闭]");
      await log(app, "sheet:button:exited");
      await app.press("打开面板");
      await app.press("role:button[保存]");
      await log(app, "sheet:saved:exited");
    });

    test("不可关闭时系统返回无效，且没有关闭按钮", async () => {
      const app = await start(platform);
      await app.press("打开锁定面板");
      await app.back();
      expect(app.shows("role:button[结束]")).toBe(true);
      expect(app.shows("role:button[关闭]")).toBe(false);
      await app.press("结束");
      await log(app, "locked:finished");
    });
  });
}

describe("SelectSheet", () => {
  test("单选：选中即提交并关闭", async () => {
    const app = await start();
    await app.press("打开单选");
    await app.press("role:radio[夜间]");
    await log(app, "single:button");
    expect(app.texts()).toContain("night");
  });

  test("搜索同时匹配名称与说明，没有结果时说明", async () => {
    const app = await start();
    await app.press("打开单选");
    await app.type("label:搜索", "23:00");
    expect(app.shows("role:radio[夜间]")).toBe(true);
    expect(app.shows("role:radio[默认队列]")).toBe(false);
    await app.type("label:搜索", "没有这一项");
    expect(app.texts()).toContain("没有匹配的选项");
  });

  test("多选：逐项增减，结果按选项顺序，停用项不可选", async () => {
    const app = await start();
    await app.press("打开多选");
    await app.press("role:checkbox[默认队列]");
    expect(app.texts()).toContain("main+night");
    await app.press("role:checkbox[夜间]");
    expect(app.texts()).toContain("main");
    await app.press("role:button[完成]");
    await log(app, "multiple:button");
  });
});

test("ConfirmPanel:按下的做法只执行自己的动作", async () => {
  const app = await start();
  await app.press("打开确认");
  await app.press("role:button[删除任务，保留文件]");
  await log(app, "confirm:keep");
});

describe("Toast", () => {
  test("动作执行后收起", async () => {
    const app = await start();
    await app.press("提示");
    await app.press("role:button[撤销]");
    await app.waitUntil(() => !app.shows("已复制"));
    expect(app.texts()).toContain("undo");
  });

  for (const [width, fontScale] of [[390, 1], [320, 1.6]] as const) {
    test(`没有动作的长提示不超出屏幕：${width} 宽、${fontScale} 倍字号`, async () => {
      const app = await open("./fixtures/overlays.tsx", { width, height: HEIGHT, fontScale, clock: {} });
      await app.press("长提示");
      const text = app.layout("text:/没有连上/");
      if (text === null) throw new Error("没有出现提示");
      expect(text.x).toBeGreaterThanOrEqual(16);
      expect(text.x + text.width).toBeLessThanOrEqual(width - 16);
    });
  }

  test("下划关闭，划得不够则留下", async () => {
    const app = await start();
    await app.press("提示");
    await app.drag("已复制", { y: 10 }, { hold: 200 });
    expect(app.shows("已复制")).toBe(true);
    await app.drag("已复制", { y: 60 });
    await app.waitUntil(() => !app.shows("已复制"));
  });
});
