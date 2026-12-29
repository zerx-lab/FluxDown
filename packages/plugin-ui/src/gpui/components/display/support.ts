// 本组在网页上与原生行为的差异。键为 `模块.导出[.成员]`。
export const limits: Record<string, string> = {
  "gpui-component.TitleBar": "浏览器里没有窗口控制按钮与拖动区域；只画标题栏本身",
  "gpui-component.TitleBar.on_close_window": "系统关闭按钮不存在：传了回调时在右端画一个关闭按钮触发它",
  "gpui-component.Notification": "通知走窗口右下角的提示层（原生在右上角）",
  "gpui-component.Progress.loading": "不定态用脉动的指示条代替原生的滑动条",
  "gpui-component.Marker.loading_style": "shimmer 用整体脉动代替扫光",
  "gpui-component.ShimmerText": "逐字调整透明度（20 帧/秒）模拟扫光，没有连续渐变",
  "gpui-component.MessageScrollerState.logical_scroll_top": "滚动位置异步量取，返回最近一次滚动事件时的值",
  "gpui-base.TextView": "正文里的图片由网页视图按页面策略加载，不经插件的 capabilities.network 授权与 8 MiB 上限",
  "gpui-fps.fps_monitor": "量的是浏览器帧间隔，没有原生的布局 / 绘制耗时分解",
  "gpui-fps.show_fps_monitor": "浮层只显示帧率、帧时间与最近 40 帧柱状图；历史仅在面板可见时采样",
};
