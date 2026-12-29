// 本组在 NSH 上做不到或有降级的接口：键 `模块.导出.方法`。
export const limits: Record<string, string> = {
  "gpui-component.MenuBar": "插件界面拿不到系统菜单栏：在元素所在位置画视图内菜单栏，不安装应用菜单",
  "gpui-component.NativeMenuTrigger": "没有系统原生菜单：用视图内弹出菜单代替",
  "gpui-component.NativeMenuTrigger.on_effect_error": "视图内菜单不会有系统菜单错误：回调只校验，不会触发",
  "gpui-component.Dialog.new": "内容随记录树直接绘制，没有打开副作用：on_effect_error 只校验，不会触发",
  "gpui-component.AlertDialog.new": "同 Dialog：on_effect_error 只校验，不会触发",
  "gpui-component.Sheet.new": "同 Dialog：on_effect_error 只校验，不会触发",
  "gpui-component.Collapsible.motion_id": "展开动画状态按元素在树中的位置保留：id 只校验",
  "gpui-component.Tooltip.on_click": "原语的点击不带指针信息：ClickEvent 的坐标为零点",
  "gpui-component.DropdownButton.on_click": "原语的点击不带指针信息：ClickEvent 的坐标为零点",
  "gpui-base.Tab.on_click": "原语的点击不带指针信息：ClickEvent 的坐标为零点",
  "gpui-component.SidebarMenuItem.on_click": "原语的点击不带指针信息：ClickEvent 的坐标为零点",
  "gpui-component.SidebarToggleButton.on_click": "原语的点击不带指针信息：ClickEvent 的坐标为零点",
};
