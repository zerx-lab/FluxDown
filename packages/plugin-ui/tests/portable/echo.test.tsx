// 输入回显保护、旧帧丢弃与节点身份保持。
import { expect, test } from "nsh/test";
import { column, frame, node, openPortable } from "./harness";

const two = (value: string) =>
  column([node("i", "input", { placeholder: "搜索", value }), node("j", "input", { placeholder: "其它" })]);

test("插件未确认前旧值不覆盖输入；确认后跟随帧", async () => {
  const app = await openPortable(two(""), { open: { clock: {} } });
  await app.type("label:搜索", "ab");
  await app.type("label:其它", "");
  await frame(app, 2, two(""));
  expect(app.value("label:搜索")).toBe("ab");
  await frame(app, 3, two("ab"));
  await frame(app, 4, two("改写"));
  expect(app.value("label:搜索")).toBe("改写");
});

test("发送后两帧仍无回显就放开", async () => {
  const app = await openPortable(two(""), { open: { clock: {} } });
  await app.type("label:搜索", "ab");
  await app.type("label:其它", "");
  await frame(app, 2, two(""));
  expect(app.value("label:搜索")).toBe("ab");
  await frame(app, 3, two(""));
  expect(app.value("label:搜索")).toBe("");
});

test("只换横幅的帧不算插件回应，已输入的内容保留", async () => {
  const app = await openPortable(two(""), { open: { clock: {} } });
  await app.type("label:搜索", "abc");
  await app.type("label:其它", "");
  await frame(app, 1, two(""), "第一次失败");
  await frame(app, 1, two(""), "第二次失败");
  await frame(app, 1, two(""), "第三次失败");
  expect(app.value("label:搜索")).toBe("abc");
});

test("聚焦时不被帧覆盖，失焦后同步", async () => {
  const app = await openPortable(two("初始"), { open: { clock: {} } });
  await app.type("label:搜索", "");
  await frame(app, 2, two("远端"));
  expect(app.value("label:搜索")).toBe("初始");
  await app.type("label:其它", "");
  expect(app.value("label:搜索")).toBe("远端");
});

test("未聚焦且无待确认输入时直接跟随帧", async () => {
  const tree = (value: string) => column([node("i", "input", { placeholder: "搜索", value })]);
  const app = await openPortable(tree("a"));
  await frame(app, 2, tree("b"));
  expect(app.value("label:搜索")).toBe("b");
});

test("旧 revision 的帧被忽略", async () => {
  const tree = (text: string) => column([node("t", "text", { text })]);
  const app = await openPortable(tree("第一版"));
  await frame(app, 5, tree("第五版"));
  await frame(app, 4, tree("第四版"), "过期横幅");
  await app.waitFor("第五版");
  expect(app.shows("第四版")).toBeFalsy();
  expect(app.shows("过期横幅")).toBeFalsy();
});

test("同一版本可以只更新横幅", async () => {
  const tree = column([node("t", "text", { text: "内容" })]);
  const app = await openPortable(tree, { banner: "会话已断开" });
  await app.waitFor("会话已断开");
  await frame(app, 1, tree);
  expect(app.shows("会话已断开")).toBeFalsy();
});

test("新帧原地更新节点：焦点与未发送内容保留", async () => {
  const tree = (title: string, extra: boolean) =>
    column([
      node("h", "text", { text: title }),
      ...(extra ? [node("x", "text", { text: "插入的节点" })] : []),
      node("i", "input", { placeholder: "搜索" }),
    ]);
  const app = await openPortable(tree("旧标题", false), { open: { clock: {} } });
  await app.type("label:搜索", "ab");
  await frame(app, 2, tree("新标题", true));
  await app.waitFor("插入的节点");
  await app.type("label:搜索", "cd");
  expect(app.value("label:搜索")).toBe("abcd");
});

test("新帧保留滚动位置", async () => {
  const rows = (suffix: string) =>
    Array.from({ length: 40 }, (_, i) => node(`r${i}`, "text", { text: `行 ${i}${suffix}` }));
  const tree = (suffix: string) => column([node("s", "scroll", { maxHeight: 120 }, rows(suffix))]);
  const app = await openPortable(tree(""));
  expect(app.layout("id:s")!.height).toBe(120);
  await app.scroll("id:s:scroll", 200);
  const before = app.layout("id:r10")!.y;
  await frame(app, 2, tree("（新）"));
  await app.waitFor("行 10（新）");
  expect(app.layout("id:r10")!.y).toBe(before);
});

test("同一 id 换了种类时按新种类重建", async () => {
  const app = await openPortable(column([node("n", "text", { text: "文字形态" })]));
  await frame(app, 2, column([node("n", "button", { text: "按钮形态" })]));
  await app.waitFor("按钮形态");
  expect(app.shows("文字形态")).toBeFalsy();
});

test("表格增删行与列更新", async () => {
  const tree = (rows: object[]) =>
    column([
      node("t", "table", {
        columns: [
          { key: "name", title: "名称" },
          { key: "size", title: "大小", kind: "bytes" },
        ],
        rows,
        emptyText: "没有任务",
      }),
    ]);
  const app = await openPortable(tree([{ key: "a", name: "甲", size: 1536 }]));
  await app.waitFor("1.5 KB");
  await frame(app, 2, tree([{ key: "b", name: "乙", size: 2 * 1024 * 1024 }, { key: "a", name: "甲", size: 10 }]));
  await app.waitFor("2 MB");
  await app.waitFor("10 B");
  await frame(app, 3, tree([]));
  await app.waitFor("没有任务");
});

test("大小单位跟随设置，数值列没有值时显示占位", async () => {
  const at = new Date(2026, 0, 2, 3, 4, 5).getTime();
  const tree = column([
    node("t", "table", {
      columns: [
        { key: "size", title: "大小", kind: "bytes" },
        { key: "speed", title: "速度", kind: "speed" },
        { key: "seen", title: "上次", kind: "time" },
      ],
      rows: [
        { key: "a", size: 2 * 1024 * 1024, speed: 1024, seen: at },
        { key: "b", size: null, speed: "x", seen: 0 },
      ],
    }),
  ]);
  const app = await openPortable(tree, { fileSizeUnits: "iec" });
  await app.waitFor("2 MiB");
  expect(app.shows("1 KiB/s")).toBeTruthy();
  expect(app.shows("2026-01-02 03:04:05")).toBeTruthy();
  expect(app.count("text:—")).toBe(3);
  await frame(app, 1, tree);
  await app.waitFor("2 MB");
});
