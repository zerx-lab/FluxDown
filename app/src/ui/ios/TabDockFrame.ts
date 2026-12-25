// iOS 底部三件的尺寸：系统标签栏、它右侧的新建按钮、上方的传输胶囊。
// 标签栏由系统排版，量到的高度写在这里，另外两件照它对齐，`dockInset()` 也从这里取。
import { signal } from "nsh";

/** 标签栏里的胶囊到两侧的留白，新建按钮到屏幕右边也用它。 */
export const EDGE = 21;
/** 三件之间的间隔。 */
export const GAP = 8;
export const CAPSULE_HEIGHT = 48;

/** 比它矮的标签栏是横排样式（iPad 的常规宽度窗口）：图标与文字在一行，胶囊只有 44 高。 */
const STACKED_BAR = 70;

/** 标签栏的高度。初始值是手机的，有没有主屏幕指示条都一样；没有系统控件的无头环境一直用它。 */
export const barHeight = signal(83);
/** 传输胶囊正在显示。 */
export const capsuleShown = signal(false);

/** 标签栏里胶囊的高度，新建按钮的直径与它相同。 */
export function pillHeight(): number {
  return barHeight() < STACKED_BAR ? 44 : 62;
}

/** 胶囊贴着标签栏的上沿，下面是系统留的空。 */
export function pillBottom(): number {
  return barHeight() - pillHeight();
}

/** 从屏幕底边到最上面一件的上沿。 */
export function tabDockHeight(): number {
  return barHeight() + (capsuleShown() ? GAP + CAPSULE_HEIGHT : 0);
}
