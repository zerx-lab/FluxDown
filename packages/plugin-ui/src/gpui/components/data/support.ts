// data 组在 NSH 上做不到、已降级的能力：`模块.导出.方法` → 原因与降级行为。
export const limits: Record<string, string> = {
  "gpui-base.Table.row_count": "NSH 的表格语义没有总行数属性；读屏按实际渲染的行计数",
  "gpui-base.Table.column_count": "NSH 的表格语义没有总列数属性；读屏按实际渲染的列计数",
  "gpui-base.Scrollbar.scroll_size": "NSH 滚动条自行测量内容尺寸，给定值不使用",
  "gpui-base.Scrollbar.viewport_from_layout": "NSH 滚动条自行测量视口，给定值不使用",
  "gpui-component.Scrollbar.viewport_from_layout": "NSH 滚动条自行测量视口，给定值不使用",
  "gpui-component.Scroll.scroll_axis": "NSH 滚动视图只有一个轴：`both` 用纵向嵌横向实现，横向条随内容滚动",
  "gpui-component.DataTable.row_header": "NSH 的行头列显示行号（gpui 是空白窄列），同样只在 cell_selectable 时出现",
  "gpui-base.dock_area.drop_indicator": "`bounds` 的窗口坐标在拖入时异步测量，首帧可能是 0；占位画在目标组内容区内，`from` 取上一个落点",
  "gpui-base.DockArea.add_panel": "面板在标签组之间移动或被切到后台时重建原生视图：脚本状态保留，原生滚动位置与未受控的输入焦点丢失",
};
