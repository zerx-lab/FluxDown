// 核心层在网页上的能力限制，供 `scripts/gen-surface.ts` 汇总成支持表。
// 键为 `模块.导出[.成员]`；各组件家族在 `components/<组>/support.ts` 以同样形状导出 `limits`（均视为降级）。

const fs = "浏览器没有文件系统，按未授权 reject";
const exec = "浏览器不能运行进程，按未授权报错";
const windowOp = "浏览器里的插件界面控制不了窗口；调用只在控制台提示一次";

/** 调用即按源码的错误形状拒绝，或没有任何效果。 */
export const unsupported: Record<string, string> = {
  "fs/promises.readFile": fs,
  "fs/promises.readdir": fs,
  "fs/promises.exists": fs,
  "fs/promises.stat": fs,
  "fs/promises.lstat": fs,
  "fs/promises.readlink": fs,
  "fs/promises.writeFile": fs,
  "fs/promises.unlink": fs,
  "fs/promises.rmdir": fs,
  "fs/promises.mkdir": fs,
  "fs/promises.rename": fs,
  "process.run": exec,
  "process.spawn": exec,
  "process.exit": "浏览器里插件不能结束进程，抛错",
  "net.connect": "浏览器没有裸 TCP，按未授权 reject",
  "gpui-kit.Window.focus_next": windowOp,
  "gpui-kit.Window.focus_prev": windowOp,
  "gpui-kit.Window.activate_window": windowOp,
  "gpui-kit.Window.minimize_window": windowOp,
  "gpui-kit.Window.zoom_window": windowOp,
  "gpui-kit.Window.start_window_move": windowOp,
  "gpui-kit.Window.toggle_fullscreen": windowOp,
};

/** 可用但与原生行为有差异。 */
export const limits: Record<string, string> = {
  "gpui-kit.NativeElement.tab_stop": "持焦点句柄的元素 `tab_stop(false)` 时仍在 Tab 顺序里：浏览器分不开“可聚焦”与“可 Tab 到”",
  "gpui-kit.NativeElement.on_key_down": "文本框聚焦时祖先按绑定补收字符键、Escape、回车与方向键，输入框自己的编辑键收不到；OTP 框不补收；事件没有 `is_held`",
  "os.homedir": "浏览器没有主目录，返回 \"~\"",
  "gpui-kit.NativeElement.with_item_to_measure_index": "虚拟列表逐行实测尺寸，忽略此设置",
  "gpui-kit.uniform_list": "可见区间内的重复键只记错误，行仍按下标绘制",
  "gpui-kit.NativeElement.on_item_secondary_click":
    "行内元素自己声明了右键处理时，行回调晚于列表祖先执行，其中的 cx.stop_propagation() 拦不住它们",
  "gpui-base.v_virtual_list": "可见区间内的重复键只记错误，行仍按下标绘制",
  "gpui-base.h_virtual_list": "可见区间内的重复键只记错误，行仍按下标绘制",
  "gpui-kit.Context.read_from_clipboard":
    "剪贴板只能异步读：返回最近一次预取（指针按下、按键按下、窗口聚焦时）的内容，init 与定时器里可能是旧值",
  "gpui-kit.Window.localStorage": "按插件存在当前浏览器里，不与桌面端共享；同时打开的两个界面各持一份，重新打开后才看到对方的改动",
  "gpui-kit.Window.is_window_active": "恒为 true",
  "gpui-kit.Window.is_fullscreen": "恒为 false",
  "gpui-kit.Window.is_maximized": "恒为 false",
  "gpui-kit.Window.bounds": "原点恒为 (0, 0)，尺寸是插件界面的尺寸",
  "gpui-kit.Background": "斜纹与棋盘没有对应能力，按覆盖率折成半透明纯色",
  "gpui-fps.fps_monitor": "使用 NSH 自带的帧率浮层",
  "gpui-fps.show_fps_monitor": "使用 NSH 自带的帧率浮层；位置与帧预算选项不生效",
};
