// schema 里的每个节点种类都要能渲染；新增种类而没有样例时这里直接失败。
import { expect, test } from "nsh/test";
import schema from "../../../../native/protocol/src/plugin_view_schema.json";
import tones from "../../../../native/protocol/src/plugin_view_tones.json";
import { TONES } from "../../src/portable/tones";
import type { ViewNode } from "../../src/protocol";
import { column, node, openPortable } from "./harness";

const columns = [{ key: "name", title: "名称" }];

/** kind → 样例节点与渲染后应出现的内容。 */
const SAMPLES: Record<string, { sample: ViewNode; shows: string }> = {
  stack: { sample: node("n", "stack", {}, [node("n/0", "text", { text: "栈内文字" })]), shows: "栈内文字" },
  scroll: { sample: node("n", "scroll", { maxHeight: 80 }, [node("n/0", "text", { text: "滚动文字" })]), shows: "滚动文字" },
  card: { sample: node("n", "card", { title: "卡片标题" }, [node("n/0", "text", { text: "卡片文字" })]), shows: "卡片标题" },
  section: { sample: node("n", "section", { title: "分区标题", description: "分区说明" }), shows: "分区说明" },
  divider: { sample: node("n", "divider"), shows: "id:n" },
  text: { sample: node("n", "text", { text: "正文" }), shows: "正文" },
  heading: { sample: node("n", "heading", { text: "大标题", level: 1 }), shows: "大标题" },
  markdown: { sample: node("n", "markdown", { text: "段落\n\n```\ncode\n```" }), shows: "段落" },
  code: { sample: node("n", "code", { text: "let a = 1;" }), shows: "let a = 1;" },
  link: { sample: node("n", "link", { text: "官网", href: "https://fluxdown.zerx.dev" }), shows: "官网" },
  image: { sample: node("n", "image", { src: "https://not-allowed", alt: "替代文字" }), shows: "替代文字" },
  badge: { sample: node("n", "badge", { text: "新" }), shows: "新" },
  progress: { sample: node("n", "progress", { value: 0.4, label: "下载进度" }), shows: "下载进度" },
  spinner: { sample: node("n", "spinner", { label: "处理中" }), shows: "处理中" },
  kv: { sample: node("n", "kv", { items: [{ key: "版本", value: "1.2.3" }] }), shows: "1.2.3" },
  callout: { sample: node("n", "callout", { tone: "warning", title: "注意", text: "磁盘快满了" }), shows: "磁盘快满了" },
  empty: { sample: node("n", "empty", { title: "暂无数据", description: "先添加一个任务" }), shows: "先添加一个任务" },
  button: { sample: node("n", "button", { text: "开始" }), shows: "开始" },
  switch: { sample: node("n", "switch", { label: "自动开始" }), shows: "自动开始" },
  checkbox: { sample: node("n", "checkbox", { label: "覆盖同名" }), shows: "覆盖同名" },
  select: {
    sample: node("n", "select", { options: [{ value: "a", label: "选项甲" }], value: "a" }),
    shows: "选项甲",
  },
  input: { sample: node("n", "input", { placeholder: "搜索" }), shows: "label:搜索" },
  textarea: { sample: node("n", "textarea", { placeholder: "备注" }), shows: "label:备注" },
  tabs: {
    sample: node("n", "tabs", { items: [{ value: "a", label: "概览" }, { value: "b", label: "文件" }], value: "a" }),
    shows: "概览",
  },
  table: { sample: node("n", "table", { columns, rows: [{ key: "1", name: "行一" }] }), shows: "行一" },
  list: { sample: node("n", "list", { items: [{ key: "1", title: "条目一", badge: "热" }] }), shows: "条目一" },
};

test("schema 中的每个种类都有样例", () => {
  expect(Object.keys(SAMPLES).sort()).toEqual(Object.keys(schema.kinds).sort());
});

for (const kind of Object.keys(schema.kinds)) {
  test(`渲染 ${kind}`, async () => {
    const entry = SAMPLES[kind]!;
    const app = await openPortable(column([entry.sample]));
    await app.waitFor(entry.shows);
    expect(app.texts().join("\n")).not.toContain("unsupported node");
  });
}

test("未知节点按 GPUI 的降级文字显示，不影响其它节点", async () => {
  const app = await openPortable(column([node("n", "hologram"), node("m", "text", { text: "其余照常" })]));
  await app.waitFor("[unsupported node: hologram]");
  await app.waitFor("其余照常");
});

test("属性缺失或类型不符时退回默认值", async () => {
  const app = await openPortable(
    column([
      node("a", "button", { text: 5, variant: "nope" }),
      node("b", "kv", { items: "x" }),
      node("c", "table", { columns: null }),
      node("d", "progress", { value: "half", label: "仍显示" }),
      node("e", "text", { text: "末尾", size: 3, tone: "rainbow" }),
    ]),
  );
  await app.waitFor("仍显示");
  await app.waitFor("末尾");
});

test("色调表与协议一致", () => {
  const expected = Object.fromEntries(
    Object.entries(tones).map(([tone, path]) => [tone, (path as string).replace("colors.", "")]),
  );
  expect(TONES).toEqual(expected);
});
