// 主题切换、根布局与各类极端文本。
import { expect, test } from "nsh/test";
import { column, node, openPortable } from "./harness";

test("手机上可伸展的一栏不被同行的按钮挤没", async () => {
  const buttons = ["暂停任务", "重新下载", "删除任务"].map((label, i) => node(`b${i}`, "button", { label }));
  const title = node("title", "stack", { grow: true }, [node("name", "text", { text: "一个比较长的任务名称" })]);
  const app = await openPortable(column([node("row", "stack", { direction: "row", gap: "sm" }, [title, ...buttons])]), {
    open: { width: 320, platform: "android" },
  });
  await app.waitFor("一个比较长的任务名称");
  expect(app.layout("id:title")!.width).toBeGreaterThanOrEqual(160);
});

test("主题事件原地换色，节点与输入内容保留", async () => {
  const tree = column([
    node("t", "text", { text: "着色文字" }),
    node("i", "input", { placeholder: "搜索" }),
  ]);
  const app = await openPortable(tree, {
    theme: { revision: 1, dark: false, tokens: { "colors.foreground": "#112233ff", "typography.sm.size": 15 } },
  });
  expect(app.spanStyle("text:着色文字").color).toBe("#112233ff");
  expect(app.spanStyle("text:着色文字").fontSize).toBe(15);
  await app.type("label:搜索", "保留");
  await app.host!.send("fluxdown.theme", { revision: 2, dark: true, tokens: { "colors.foreground": "#ddeeffff" } });
  expect(app.spanStyle("text:着色文字").color).toBe("#ddeeffff");
  expect(app.value("label:搜索")).toBe("保留");
});

test("缺键时按明暗两套默认值", async () => {
  const app = await openPortable(column([node("t", "text", { text: "默认色" })]));
  expect(app.spanStyle("text:默认色").color).toBe("#09090bff");
  await app.host!.send("fluxdown.theme", { revision: 2, dark: true, tokens: {} });
  expect(app.spanStyle("text:默认色").color).toBe("#f5f5f7ff");
});

test("根节点是可增长的纵向栈时占满高度，否则整体可滚动", async () => {
  const grow = await openPortable(column([node("t", "text", { text: "顶部" })], { grow: true }));
  expect(grow.layout("id:root")!.height).toBeGreaterThan(800);

  const rows = Array.from({ length: 80 }, (_, i) => node(`r${i}`, "text", { text: `行 ${i}` }));
  const tall = await openPortable(column(rows));
  const before = tall.layout("id:r0")!.y;
  await tall.scroll("id:portable-root", 300);
  expect(tall.layout("id:r0")!.y).toBeLessThan(before);
});

test("超长、空、CJK 与换行文本不撑破容器", async () => {
  const long = "a".repeat(2000);
  const cjk = "很长的中文内容".repeat(200);
  const app = await openPortable(
    column([
      node("long", "text", { text: long, truncate: true }),
      node("wrap", "text", { text: cjk }),
      node("empty", "text", { text: "" }),
      node("lines", "text", { text: "第一行\n第二行" }),
      node("btn", "button", { text: cjk }),
      node("badge", "badge", { text: cjk }),
      node("tabs", "tabs", { items: [{ value: "a", label: long }], value: "a" }),
      node("kv", "kv", { items: [{ key: cjk, value: long }] }),
      node("table", "table", { columns: [{ key: "n", title: cjk }], rows: [{ key: "1", n: long }] }),
      node("list", "list", { items: [{ key: "1", title: cjk, description: long, badge: "热" }] }),
      node("card", "card", { title: "" }, []),
      node("none", "table", { columns: [], rows: [] }),
      node("blank", "list", { items: [] }),
    ]),
  );
  for (const id of ["long", "wrap", "lines", "btn", "badge", "tabs", "kv", "table", "list"]) {
    const box = app.layout(`id:${id}`)!;
    expect(box.width).toBeGreaterThan(0);
    expect(box.x + box.width).toBeLessThanOrEqual(720);
  }
  expect(app.layout("id:long")!.height).toBeLessThan(30);
  expect(app.layout("id:lines")!.height).toBeGreaterThan(30);
});
