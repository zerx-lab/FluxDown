// 本组在 NSH 上做不到或有降级的接口：键 `模块.导出.方法`。
export const limits: Record<string, string> = {
  "gpui-component.Textarea.token": "NSH 输入框不能内嵌元素：行内标记按纯文字显示，渲染回调不调用",
  "gpui-component.Textarea.on_token_click": "没有行内标记元素，回调不会触发",
  "gpui-component.Textarea.on_token_hover": "没有行内标记元素，回调不会触发",
  "gpui-component.InputGroupTextarea.token": "同 Textarea.token：标记按纯文字显示",
  "gpui-component.InputGroupTextarea.on_token_click": "没有行内标记元素，回调不会触发",
  "gpui-component.InputGroupTextarea.on_token_hover": "没有行内标记元素，回调不会触发",
  "gpui-base.Textarea.token": "同 component.Textarea.token：标记按纯文字显示",
  "gpui-base.TextareaState.set_soft_wrap": "NSH 多行输入框始终换行：设置被记录但不改变排版",
  "gpui-base.TextareaState.on": "原生输入框不上报回车的修饰键：submit 事件的 shift 恒为 false；set_submit_on_enter(true) 时 Shift+Enter 只换行、不发 submit",
  "gpui-base.OtpInput.cell_active_style": "激活格只能经类名变体表达：仅边框色、底色、文字色与边框宽度生效",
  "gpui-base.SliderThumb.hover": "滑块由 nsh/base 绘制：部件上的 hover / active / focus 样式与 transition 不生效",
  "gpui-base.Radio.set_position": "组内序号与总数由 nsh/base RadioGroup 的结构向读屏软件报告，脚本给的值只校验不使用",
  "gpui-component.DatePickerState": "日期与星期按宿主 locale 经 Intl 书写；应用未携带该语言的区域数据时回落英文。有选中日期时重新打开停在该日期所在月份(原生停在上次翻到的月份)",
  "gpui-component.Calendar": "按日期格不把焦点移到日历(原生移过去,随后可用方向键):方向键要先用 Tab 进入日历,原先聚焦的文本框保持焦点",
  "gpui-component.ColorPicker": "浮层只有常用色、色阶与十六进制输入框:没有 HSLA 滑块页,悬停色块与键入中的颜色不预览",
  "gpui-component.CalendarState": "有选中日期时,日历重新挂载回到该日期所在月份(原生停在离开时翻到的月份)",
};
