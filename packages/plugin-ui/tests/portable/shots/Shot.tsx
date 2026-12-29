// 截图用样例：进程内宿主替身 + 覆盖全部节点种类的树（真实平台运行不支持 host 桩）。
import { mount } from "nsh";
import { PortableApp } from "../../../src/portable/App";
import type { PortableBridge } from "../../../src/portable/bridge";
import type { ViewNode } from "../../../src/protocol";
import { column, IMAGE_ID, node } from "../tree";

const IMAGE = "data:image/png;base64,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";

const text = (id: string, value: string, p: Record<string, unknown> = {}) => node(id, "text", { text: value, ...p });

const tree: ViewNode = column(
  [
    node("h1", "heading", { text: "可移植视图样例", level: 1 }),
    node("h2", "heading", { text: "二级标题", level: 2 }),
    node("h3", "heading", { text: "三级标题", level: 3 }),
    node("tones", "stack", { direction: "row", gap: "md", wrap: true }, [
      ...["neutral", "accent", "success", "warning", "danger", "info", "muted"].map((tone) =>
        text(`tone-${tone}`, tone, { tone }),
      ),
    ]),
    text("trunc", "超长单行文本会在末尾省略：" + "下载链接 https://example.com/very/long/path ".repeat(6), { truncate: true }),
    text("mono", "等宽 mono 0123456789", { mono: true, size: "xs" }),
    node("badges", "stack", { direction: "row", gap: "xs" }, [
      ...["neutral", "accent", "success", "warning", "danger", "info", "muted"].map((tone) =>
        node(`badge-${tone}`, "badge", { text: tone, tone }),
      ),
    ]),
    node("buttons", "stack", { direction: "row", gap: "sm", wrap: true, align: "center" }, [
      node("b1", "button", { text: "主要按钮", variant: "primary" }),
      node("b2", "button", { text: "描边按钮" }),
      node("b3", "button", { text: "幽灵按钮", variant: "ghost" }),
      node("b4", "button", { text: "删除", variant: "danger" }),
      node("b5", "button", { text: "停用", disabled: true }),
      node("b6", "button", { text: "进行中", variant: "primary", loading: true }),
    ]),
    node("toggles", "stack", { direction: "row", gap: "lg", wrap: true, align: "center" }, [
      node("sw1", "switch", { label: "自动开始", checked: true }),
      node("sw2", "switch", { label: "静默下载" }),
      node("cb1", "checkbox", { label: "覆盖同名", checked: true }),
      node("cb2", "checkbox", { label: "保留种子" }),
      node("cb3", "checkbox", { label: "已停用", disabled: true, checked: true }),
    ]),
    node("form", "stack", { direction: "row", gap: "sm", align: "center" }, [
      node("input", "input", { placeholder: "搜索歌曲 / 歌手", value: "晴天" }),
      node("select", "select", {
        options: [
          { value: "a", label: "无损 FLAC" },
          { value: "b", label: "高品质 MP3" },
        ],
        value: "a",
      }),
      node("secret", "input", { kind: "password", placeholder: "访问令牌" }),
    ]),
    node("textarea", "textarea", { placeholder: "批量链接，每行一个", rows: 3, value: "第一行\n第二行" }),
    node("tabs", "tabs", {
      items: [
        { value: "a", label: "概览" },
        { value: "b", label: "文件列表" },
        { value: "c", label: "节点" },
      ],
      value: "b",
    }),
    node("card", "card", { title: "卡片标题" }, [
      node("kv", "kv", {
        items: [
          { key: "版本", value: "1.2.3" },
          { key: "保存位置", value: "/Users/example/Downloads/一个很长的目录名称/子目录/再一层子目录/文件.zip" },
        ],
      }),
      node("divider", "divider"),
      node("progress", "progress", { value: 0.62, label: "下载进度 62%" }),
      node("indeterminate", "progress", { label: "正在连接" }),
      node("spinner", "spinner", { label: "处理中" }),
    ]),
    node("section", "section", { title: "分区标题", description: "分区说明文字" }, [
      node("c1", "callout", { tone: "info", title: "提示", text: "解析完成，共 3 个文件。" }),
      node("c2", "callout", { tone: "success", text: "已加入下载队列。" }),
      node("c3", "callout", { tone: "warning", title: "注意", text: "磁盘剩余空间不足 2 GB。" }),
      node("c4", "callout", { tone: "danger", title: "失败", text: "服务器返回 403。" }),
    ]),
    node("table", "table", {
      maxHeight: 180,
      columns: [
        { key: "name", title: "名称" },
        { key: "size", title: "大小", kind: "bytes", width: 80 },
        { key: "speed", title: "速度", kind: "speed", width: 90 },
        { key: "progress", title: "进度", kind: "progress", width: 110 },
        { key: "state", title: "状态", kind: "badge", width: 70 },
      ],
      rows: [
        { key: "1", name: "ubuntu-26.04-desktop-amd64.iso", size: 6144000000, speed: 12582912, progress: 0.42, state: { text: "下载中", tone: "accent" } },
        { key: "2", name: "一个名字非常非常长的中文文件名需要被省略掉.mkv", size: 734003200, speed: 0, progress: 1, state: { text: "完成", tone: "success" } },
        { key: "3", name: "broken.bin", size: 1024, speed: 0, progress: 0.1, state: { text: "失败", tone: "danger" } },
      ],
      rowActions: [
        { id: "open", label: "打开" },
        { id: "remove", label: "删除", tone: "danger" },
      ],
    }),
    node("list", "list", {
      maxHeight: 180,
      items: [
        { key: "1", title: "晴天", description: "周杰伦 - 叶惠美", badge: "无损", tone: "success" },
        { key: "2", title: "稻香", description: "周杰伦 - 魔杰座", badge: "MP3" },
        { key: "3", title: "没有说明的条目" },
      ],
    }),
    node("scroll", "scroll", { maxHeight: 60 }, [
      ...Array.from({ length: 8 }, (_, i) => text(`line-${i}`, `滚动区域第 ${i + 1} 行`)),
    ]),
    node("markdown", "markdown", {
      text: "段落里有 **粗体**、`行内代码` 与 [链接](https://fluxdown.zerx.dev)。\n\n- 条目一\n- 条目二\n\n```sh\nfluxdown add https://example.com/a.zip\n```",
    }),
    node("code", "code", { text: "const answer = 42;\nconsole.log(answer);" }),
    node("link", "link", { text: "打开项目主页", href: "https://fluxdown.zerx.dev" }),
    node("image", "image", { src: `flux-image:${IMAGE_ID}`, alt: "预览图", width: 160 }),
    node("empty", "empty", { title: "暂无数据", description: "先添加一个任务" }),
    node("unknown", "hologram"),
  ],
  { gap: "md", padding: "lg" },
);

export function mountShot(dark: boolean): void {
  const bridge: PortableBridge = {
    params: {
      mode: "portable",
      identity: "demo@demo",
      view: "main",
      taskId: null,
      locale: "zh-CN",
      theme: { revision: 1, dark, tokens: {} },
      closable: false,
      routes: [],
      privileged: false,
      portable: { revision: 1, tree, banner: null, fileSizeUnits: "legacy" },
    },
    on: () => () => {},
    call: (name) => Promise.resolve((name === "portable.image" ? IMAGE : null) as never),
    post: () => {},
  };

  mount(() => <PortableApp bridge={bridge} />);
}
