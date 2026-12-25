// iOS 的系统面板：三种高度、关闭原因与退场次序、拦下关闭、叠两层、键盘。
// 无头环境没有下滑手势，`back` 与它走同一个入口：能收起时原因是 `back`，关不掉时是 `swipe`。
import { type App, describe, expect, open, test } from "nsh/test";

const SAFE_BOTTOM = 34;

const start = (size: { width?: number; height: number } = { height: 844 }) =>
  open("./fixtures/systemSheet.tsx", {
    platform: "ios",
    ...size,
    clock: {},
    safeArea: { top: 47, right: 0, bottom: SAFE_BOTTOM, left: 0 },
  });

const until = (app: App, events: string) => app.waitUntil(() => app.texts().includes(events));

describe("三种高度", () => {
  for (const size of ["随内容", "半屏", "全高"]) {
    test(`${size}：关闭键与系统收起各报各的原因，收完才报告退场`, async () => {
      const app = await start();
      await app.press(`role:button[${size}]`);
      await app.press("role:button[关闭]");
      await until(app, "button exited");
      await app.press(`role:button[${size}]`);
      await app.back();
      await until(app, "back exited");
    });
  }

  test("自带滚动的内容排在标题栏与操作区之间", async () => {
    const app = await start();
    await app.press("role:button[全高]");
    const first = app.layout("id:row-1");
    await app.scroll("id:row-16", 5000);
    const last = app.layout("id:row-16");
    const save = app.layout("role:button[保存]");
    if (first === null || last === null || save === null) throw new Error("面板没有打开");
    // 系统标题栏至少 44 高。
    expect(first.y).toBeGreaterThanOrEqual(44);
    expect(last.y + last.height).toBeLessThanOrEqual(save.y);
  });
});

describe("拦下关闭", () => {
  test("事先说明会先问：留在原位，输入还在；没有内容时直接收起", async () => {
    const app = await start();
    await app.press("role:button[会先问]");
    await app.type("label:名称", "abc");
    await app.back();
    // 不推进时钟：面板一直都在，不是收起后又放回来的。
    expect(app.shows("id:kept")).toBe(true);
    expect(app.value("label:名称")).toBe("abc");
    await until(app, "kept:swipe");
    await app.clear("label:名称");
    await app.back();
    await until(app, "kept:swipe back exited");
  });

  test("没有事先说明：收起后外层没关就放回来，输入还在", async () => {
    const app = await start();
    await app.press("role:button[没有说明]");
    await app.type("label:名称", "abc");
    await app.back();
    await app.clock!.runFor(1500);
    expect(app.shows("id:kept")).toBe(true);
    expect(app.value("label:名称")).toBe("abc");
    await app.clear("label:名称");
    await app.press("role:button[关闭]");
    await until(app, "kept:back button exited");
  });
});

test("叠两层：选完只收起上面一层，下面的输入还在，再关下面的", async () => {
  const app = await start();
  await app.press("role:button[随内容]");
  await app.type("label:名称", "abc");
  await app.press("role:button[选择队列]");
  await app.press("role:radio[夜间]");
  await app.waitFor("id:inner", { state: "gone" });
  expect(app.value("label:名称")).toBe("abc");
  await app.press("role:button[关闭]");
  await until(app, "button exited");
});

test("子面板开着时从横屏转回竖屏：下面那层的操作区仍在底部，不会压到标题栏上", async () => {
  const app = await start({ width: 874, height: 402 });
  await app.press("role:button[随内容]");
  await app.press("role:button[选择队列]");
  await app.setViewport(402, 874);
  const save = app.layout("role:button[保存]");
  expect(save?.y).toBeGreaterThan(874 / 2);
});

test("输入时操作区停在键盘上方；没有在输入时来的键盘是菜单带出来的，不算", async () => {
  const app = await start();
  await app.press("role:button[随内容]");
  const bottom = () => {
    const save = app.layout("role:button[保存]");
    if (save === null) throw new Error("没有显示操作区");
    return save.y + save.height;
  };
  const resting = bottom();
  await app.setKeyboardHeight(300);
  expect(bottom()).toBe(resting);
  await app.setKeyboardHeight(0);
  await app.type("label:名称", "a");
  await app.setKeyboardHeight(300);
  // 平时离底边是安全区的高度，输入时离键盘 12。
  expect(resting - bottom()).toBe(300 + 12 - SAFE_BOTTOM);
});
