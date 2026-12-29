# gpui-shell 兼容层

网页上运行旧的 GPUI Shell 插件脚本（PC 仍原生运行）。事实源是 gpui-shell 源码 `crates/shell`，行为与报错文字照它。

## 分层

- `element.ts` 记录器：脚本的链式调用只登记成 `Node` 树，不碰渲染。
- `style.ts` / `styles.gen.ts` 样式名 → NSH 样式；`view.ts` / `context.ts` / `window.ts` 运行时。
- `render/` 记录树 → NSH；`components/` 按家族注册；`modules.ts` 模块名 → 导出。

## 加一个家族

1. 新建 `components/<组>/<家族>.tsx`，在组的 `index.ts` 里 import。
2. `const make = component("组件库.名字", { draw: Draw, methods })`，末尾 `provide("gpui-base" | "gpui-component" | …, { 导出名 })`。
3. `Draw` 只执行一次：经 `props.node()`、`props.ink()`、`props.frame` 在绑定里读；根元素展开 `frame.events`、`frame.testID` 和样式。
4. 做不到或有差异的接口写进 `components/<组>/support.ts`：`export const limits: Record<string, string>`，键 `模块.导出[.成员]`。不许静默忽略。
5. 重跑 `bun scripts/gen-surface.ts`。
6. 颜色用 `colors()` / `kitColors()`（宿主主题下按桌面端 `project_onto_kit` 投影）；`theme()` 只给脚本的 `cx.theme()`。

## 可用助手

| 用途 | 位置 |
| --- | --- |
| 构造参数、属性、事件方法 | `registry.ts`：`elementId`、`record`、`listen` |
| 子节点 / 插槽 | `render/draw.tsx`：`Kids`、`Slot`；`element.ts`：`fill` |
| 调脚本回调 | `render/events.ts`：`call`、`bubble`、`emitTo`（状态对象的 `.on`） |
| 渲染后才执行的元素回调（虚拟行、行数据、单元格） | `element.ts`：`inLayout`，回调末参传 `callContext(ownerOf(node))` |
| 主题与文字 | `theme.ts`：`colors()`；`render/text.ts`：`textStyle(ink())`；`../ui` 共用控件 |

没有交互的覆盖层要加 `pointerEvents: "none"`。文字样式不级联，用 `ink` 手工传给 `Text`。

## 测试与生成

- `tests/gpui/core.test.tsx`：纯 JS 场景（`scenarios.js`）经 `app.tsx` 挂载；脚本只用模块导出。
- `nsh test tests/gpui/surface.test.tsx`：接口全集可访问且已登记。
- `bun scripts/run-plugins.ts`：真实插件脚本链接运行。
- `bun scripts/story-shots.ts <js_story 目录>`：官方示例画廊 80 页原样运行并截图；`--native` 生成单页入口，供 `gpui-shell run -d` 原生运行后对比。
- `bun scripts/gen-surface.ts [--check]`：声明或 `support.ts` 变化后重新生成 `surface.gen.json` 与 `support.json`。
- `bun scripts/gen-icons.ts`：宿主图标打包。
- `cargo +stable run -p fluxdown_ui_plugin_ui --example gen_gpui_styles [-- --check]`：样式表（见下）。

## 边界

- `cx.read_from_clipboard()` 返回最近一次预取（指针按下、按键按下、窗口聚焦）的内容。
- 事件在 NSH 里异步到达，回调里无法阻止系统默认行为。
