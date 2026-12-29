// 每种事件的载荷（`portable.event`）与外链打开。
import { expect, test } from "nsh/test";
import { column, events, frame, node, openPortable } from "./harness";

test("按钮发 press；禁用与进行中不发", async () => {
  const app = await openPortable(
    column([
      node("go", "button", { text: "开始", variant: "primary" }),
      node("off", "button", { text: "停用", disabled: true }),
      node("busy", "button", { text: "进行中", loading: true }),
    ]),
  );
  expect(app.enabled("停用")).toBeFalsy();
  expect(app.enabled("进行中")).toBeFalsy();
  await app.press("开始");
  expect(events(app)).toEqual([{ node: "go", event: { type: "press" } }]);
});

test("开关与复选框发 change，值为用户要的状态", async () => {
  const app = await openPortable(
    column([
      node("s", "switch", { label: "自动开始", checked: false }),
      node("c", "checkbox", { label: "覆盖同名", checked: true }),
      node("d", "checkbox", { label: "只读项", disabled: true }),
    ]),
  );
  await app.press("自动开始");
  await app.press("覆盖同名");
  expect(app.enabled("只读项")).toBeFalsy();
  expect(events(app)).toEqual([
    { node: "s", event: { type: "change", value: true } },
    { node: "c", event: { type: "change", value: false } },
  ]);
});

test("下拉框以插件给的值为准：拒绝后弹回，空值清空", async () => {
  const options = [
    { value: "a", label: "选项甲" },
    { value: "b", label: "选项乙" },
  ];
  const tree = (value: string) => column([node("q", "select", { options, placeholder: "请选择", value })]);
  const app = await openPortable(tree("a"), { open: { clock: {} } });
  await app.press("label:请选择");
  await app.press("选项乙");
  await app.waitFor("选项乙");
  // 插件重绘出同样的树：没有新帧，到时限弹回。
  await app.clock!.runFor(3000);
  await app.waitFor("选项甲");
  // 插件采纳后保持。
  await app.press("label:请选择");
  await app.press("选项乙");
  await frame(app, 2, tree("b"));
  await app.clock!.runFor(3000);
  expect(app.shows("选项乙")).toBeTruthy();
  await frame(app, 3, tree(""));
  await app.waitFor("请选择");
});

test("下拉选择发 change，选中项立即显示", async () => {
  const options = [
    { value: "a", label: "选项甲" },
    { value: "b", label: "选项乙" },
  ];
  const app = await openPortable(column([node("q", "select", { options, placeholder: "请选择" })]));
  await app.waitFor("请选择");
  await app.press("label:请选择");
  await app.press("选项乙");
  await app.waitFor("选项乙");
  expect(events(app)).toEqual([{ node: "q", event: { type: "change", value: "b" } }]);
});

test("标签页发 change", async () => {
  const items = [
    { value: "a", label: "概览" },
    { value: "b", label: "文件" },
  ];
  const app = await openPortable(column([node("t", "tabs", { items, value: "a" })]));
  await app.press("文件");
  expect(events(app)).toEqual([{ node: "t", event: { type: "change", value: "b" } }]);
});

test("输入框 300ms 去抖后只发最后一次内容", async () => {
  const app = await openPortable(column([node("i", "input", { placeholder: "搜索" })]), { open: { clock: {} } });
  await app.type("label:搜索", "abc");
  await app.clock!.runFor(299);
  expect(events(app)).toEqual([]);
  await app.clock!.runFor(1);
  expect(events(app)).toEqual([{ node: "i", event: { type: "change", value: "abc" } }]);
  await app.clock!.runFor(1000);
  expect(events(app)).toHaveLength(1);
});

test("回车立即发出 change 再发 submit", async () => {
  const app = await openPortable(column([node("i", "input", { placeholder: "搜索" })]), { open: { clock: {} } });
  await app.type("label:搜索", "晴天");
  await app.submit("label:搜索");
  expect(events(app)).toEqual([
    { node: "i", event: { type: "change", value: "晴天" } },
    { node: "i", event: { type: "submit", value: "晴天" } },
  ]);
  await app.clock!.runFor(1000);
  expect(events(app)).toHaveLength(2);
});

test("失焦立即发出尚未发送的输入", async () => {
  const app = await openPortable(
    column([node("i", "input", { placeholder: "搜索" }), node("j", "input", { placeholder: "其它" })]),
    { open: { clock: {} } },
  );
  await app.type("label:搜索", "x");
  await app.type("label:其它", "");
  expect(events(app)).toEqual([{ node: "i", event: { type: "change", value: "x" } }]);
});

test("多行输入发带换行的 change，不发 submit", async () => {
  const app = await openPortable(column([node("m", "textarea", { placeholder: "备注", rows: 3 })]), {
    open: { clock: {} },
  });
  await app.type("label:备注", "第一行\n第二行");
  await app.clock!.runFor(300);
  expect(events(app)).toEqual([{ node: "m", event: { type: "change", value: "第一行\n第二行" } }]);
});

test("表格行发 select，行内操作只发 rowAction", async () => {
  const app = await openPortable(
    column([
      node("t", "table", {
        columns: [{ key: "name", title: "名称" }],
        rows: [{ key: "k1", name: "第一个" }],
        rowActions: [
          { id: "open", label: "打开" },
          { id: "drop", label: "删除", tone: "danger" },
        ],
      }),
    ]),
  );
  await app.press("打开");
  await app.press("删除");
  await app.press("第一个");
  expect(events(app)).toEqual([
    { node: "t", event: { type: "rowAction", key: "k1", action: "open" } },
    { node: "t", event: { type: "rowAction", key: "k1", action: "drop" } },
    { node: "t", event: { type: "select", key: "k1" } },
  ]);
});

test("列表项发 select", async () => {
  const items = [
    { key: "a", title: "甲" },
    { key: "b", title: "乙", description: "说明" },
  ];
  const app = await openPortable(column([node("l", "list", { items })]));
  await app.press("乙");
  expect(events(app)).toEqual([{ node: "l", event: { type: "select", key: "b" } }]);
});

test("外链交给宿主打开；非 http(s) 链接不可点", async () => {
  const app = await openPortable(
    column([
      node("a", "link", { text: "官网", href: "https://fluxdown.zerx.dev" }),
      node("b", "link", { text: "脚本", href: "javascript:alert(1)" }),
    ]),
  );
  await app.press("官网");
  await expect(app.press("脚本")).rejects.toThrow();
  expect(app.host!.posts()).toEqual([{ name: "fluxdown.openUrl", data: { url: "https://fluxdown.zerx.dev" } }]);
  expect(events(app)).toEqual([]);
});

test("事件发送失败时在内容上方提示，下一帧清除", async () => {
  const tree = column([node("go", "button", { text: "开始" })]);
  const app = await openPortable(tree, {
    handlers: {
      "portable.event": () => {
        throw new Error("会话已失效");
      },
    },
  });
  await app.press("开始");
  await app.waitFor("会话已失效");
  await app.host!.send("portable.frame", { revision: 2, tree, banner: null });
  expect(app.shows("会话已失效")).toBeFalsy();
});
