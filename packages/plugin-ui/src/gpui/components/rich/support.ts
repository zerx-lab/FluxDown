// 本组在 NSH 上的降级行为：键 `模块.导出.方法`。
const palette = "插件主题没有图表色:系列固定用 gpui 默认主题的 chart_1 / chart_2,不随插件主题色变化";

export const limits: Record<string, string> = {
  "gpui-component.BarChart": palette,
  "gpui-component.LineChart": palette,
  "gpui-component.AreaChart": palette,
  "gpui-component.PieChart": palette,
  "gpui-component.RadarChart": palette,
  "gpui-component.Diff": "多文件 patch 的文件头与分隔行由原生视图限定为一行高（21px），比 gpui 紧凑；语法高亮配色用 NSH 内置的",
  "gpui-component.Editor": "语法高亮配色用 NSH 内置的（仅 Rust 注释按 gpui 默认色覆盖），与 gpui 默认主题略有差异",
  "gpui-component.Diff.header_visible": "多文件 patch 关闭文件头后，原生视图仍为每个文件保留一行空白",
  "gpui-component.Diff.hunk_separator": "原生分隔行固定一行高：simple 画成这一行里的 1px 细线",
  "gpui-component.Settings.size": "尺寸只作用于侧栏菜单与搜索框字号，内容区与字段控件不随之缩放",
};
