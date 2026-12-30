import { type App, describe, type Dialog, expect, open, test } from "nsh/test";
import { armedSide } from "../swipe";

const start = () => open("./fixtures/rows.tsx", { height: 1000, clock: {} });
const x = (app: App, name: string) => app.layout(`id:swipe-${name}`)?.x;

test("尾部控件太长时移到文字下面，说明占满一行；短的仍在右侧", async () => {
  const app = await start();
  const box = (id: string) => app.layout(`id:${id}`)!;
  expect(box("end-short").x).toBeGreaterThanOrEqual(box("row-short").x + box("row-short").width - 1);
  expect(box("end-long").y).toBeGreaterThanOrEqual(box("row-long").y + box("row-long").height - 1);
  expect(box("row-long").width).toBeGreaterThan(box("row-short").width);
});

describe("SwipeRow", () => {
  test("右滑越过触发点松手才执行，且只执行一次", async () => {
    const app = await start();
    await app.drag("id:swipe-A", { x: 60 }, { hold: 200 });
    expect(app.texts()).toContain("-");
    await app.drag("id:swipe-A", { x: 140 }, { hold: 200 });
    expect(app.texts()).toContain("swipe 暂停 A");
  });

  test("越过触发点后拖回来就不再执行；没有动作的一侧永远不触发", () => {
    const both = { leading: true, trailing: true };
    expect([40, 88, 140, 60].map((offset) => armedSide(offset, 390, both))).toEqual([null, "leading", "leading", null]);
    expect([-100, -220, -120].map((offset) => armedSide(offset, 390, both))).toEqual([null, "trailing", null]);
    expect(armedSide(300, 390, { leading: false, trailing: true })).toBeNull();
    expect(armedSide(-380, 390, { leading: true, trailing: false })).toBeNull();
  });

  test("左滑露出按钮，再点才执行", async () => {
    const app = await start();
    await app.drag("id:swipe-A", { x: -100 }, { hold: 200 });
    expect(app.texts()).toContain("-");
    await app.press("role:button[删除 A]");
    expect(app.texts()).toContain("press 删除 A");
  });

  test("左滑到底松手即执行，页面能与点按区分", async () => {
    const app = await start();
    await app.drag("id:swipe-A", { x: -190 }, { hold: 200 });
    expect(app.texts()).toContain("-");
    await app.drag("id:swipe-A", { x: -190 }, { hold: 200 });
    expect(app.texts()).toContain("swipe 删除 A");
  });

  test("同时只有一行露出动作，点行内收回", async () => {
    const app = await start();
    await app.drag("id:swipe-A", { x: -100 }, { hold: 200 });
    expect(app.shows("role:button[删除 A]")).toBe(true);
    await app.drag("id:swipe-B", { x: -100 }, { hold: 200 });
    expect(app.shows("role:button[删除 A]")).toBe(false);
    expect(app.shows("role:button[删除 B]")).toBe(true);
    await app.press("id:swipe-row-close");
    expect(app.shows("role:button[删除 B]")).toBe(false);
    expect(app.texts()).toContain("-");
  });

  test("行视图换成另一项时收回；只读时不能滑", async () => {
    const app = await start();
    await app.drag("id:swipe-B", { x: -100 }, { hold: 200 });
    await app.press("换成另一项");
    expect(app.shows("role:button[删除 B]")).toBe(false);
    await app.press("设为只读");
    await app.drag("id:swipe-A", { x: 200 }, { hold: 200 });
    expect(app.texts()).toContain("-");
  });

  test("行视图换过一次之后，停用时仍会收回，动作按不到", async () => {
    const app = await start();
    await app.press("换成另一项");
    await app.drag("id:swipe-B", { x: -100 }, { hold: 200 });
    expect(app.shows("role:button[删除 B]")).toBe(true);
    await app.press("设为只读");
    expect(app.shows("role:button[删除 B]")).toBe(false);
    expect(x(app, "B")).toBe(0);
  });

  test("纵向拖动不触发滑动", async () => {
    const app = await start();
    await app.drag("id:swipe-A", { x: 100, y: 200 }, { hold: 200 });
    expect(app.texts()).toContain("-");
    expect(x(app, "A")).toBe(0);
  });
});

describe("Row", () => {
  test("右侧的控件此刻没有时不占位置，箭头与别的行对齐；大字号也留在右侧", async () => {
    for (const fontScale of [1, 1.6]) {
      const app = await open("./fixtures/rows.tsx", { width: 390, height: 1600, fontScale, clock: {} });
      const width = (row: string) => app.layout(`id:row-${row}`)?.width;
      expect([width("plain"), width("copy"), width("control"), width("parts")]).toEqual([390, 390, 390, 390]);
      await app.press("设为只读");
      expect([width("control"), width("parts")]).toEqual([390 - 48 - 16, 390 - 48 - 16]);
    }
  });
});

describe("SelectableRow", () => {
  test("多选时整行勾选，行内按钮不响应；结束后恢复", async () => {
    const app = await start();
    await app.press("role:checkbox[项 s2]");
    expect(app.texts()).toContain("选中 s1s2");
    await app.press("role:checkbox[项 s1]");
    expect(app.texts()).toContain("选中 s2");
    expect(app.texts()).toContain("-");
    await app.press("结束多选");
    await app.press("内容 s1");
    expect(app.texts()).toContain("打开 s1");
  });

  test("从左侧划过几行，全部变成与起点相反的状态", async () => {
    const app = await start();
    await app.drag("id:s2-sweep", { y: 112 });
    expect(app.texts()).toContain("选中 s1s2s3s4");
    await app.drag("id:s4-sweep", { y: -168 });
    expect(app.texts()).toContain("选中 无");
  });

  test("点按勾选区只切换这一行", async () => {
    const app = await start();
    await app.press("id:s3-sweep");
    expect(app.texts()).toContain("选中 s1s3");
  });
});

describe("ReorderList", () => {
  test("拖动把手换位，松手后给出新顺序", async () => {
    const app = await start();
    const height = app.layout("text:甲")!.height;
    expect(height).toBeGreaterThan(0);
    await app.drag("role:button[调整顺序 甲]", { y: 120 }, { hold: 200 });
    await app.waitUntil(() => app.texts().includes("顺序 乙丙甲丁"));
  });

  test("Android 点按把手也能上移下移，首尾没有做不到的项", async () => {
    const app = await open("./fixtures/rows.tsx", { platform: "android", height: 1000 });
    await app.press("role:button[调整顺序 甲]");
    expect(app.shows("上移")).toBe(false);
    await app.press("下移");
    await app.waitUntil(() => app.texts().includes("顺序 乙甲丙丁"));
  });

  test("iOS 点按把手弹出操作表，写明是哪一项；取消时不动", async () => {
    const app = await open("./fixtures/rows.tsx", { platform: "ios" });
    const sheets: Dialog[] = [];
    const answers = ["取消", "下移"];
    app.onDialog((dialog) => {
      sheets.push(dialog);
      return answers.shift() ?? null;
    });
    await app.press("role:button[调整顺序 甲]");
    await app.waitUntil(() => sheets.length === 1);
    expect(app.texts()).toContain("顺序 甲乙丙丁");
    await app.press("role:button[调整顺序 甲]");
    await app.waitUntil(() => app.texts().includes("顺序 乙甲丙丁"));
    expect(sheets[1]).toMatchObject({ title: "甲", sheet: true, buttons: ["下移", "取消"] });
  });
});
