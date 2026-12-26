// 组件读取的环境量。函数都是响应式的：在 JSX 表达式或 effect 里调用。
import { fontScale, platform, safeArea, windowSize } from "nsh";
import { landscapeWidth, shortHeight, stackedFontScale, typingHeight, wideWidth } from "../theme/tokens";
import { typedKeyboard } from "./ios/menusKeyboard";
import { tabDockHeight } from "./ios/TabDockFrame";

/** 平板与展开的折叠屏：内容分两栏。 */
export function isWide(): boolean {
  return windowSize().width >= wideWidth;
}

/** 窗口矮，首屏只放得下几行。 */
export function isShort(): boolean {
  return windowSize().height < shortHeight;
}

/** 手机横屏：高度不够、宽度有余，占高度的导航与操作区都挪到侧边。 */
export function isLandscape(): boolean {
  return isShort() && windowSize().width >= landscapeWidth;
}

/** 导航是左侧窄栏，不是悬浮底部栏。 */
export function hasRail(): boolean {
  return isWide() || isLandscape();
}

/** 比系统的任何导航栏都高的底部安全区，只可能是键盘撑起来的。 */
const TALLEST_BAR = 100;

/** Android 10 及以下，页面上的键盘不单独报告，只把底部安全区变高；面板里照常报告。 */
function keyboardInSafeArea(): number {
  const { bottom } = safeArea();
  return bottom > TALLEST_BAR ? bottom : 0;
}

/** 键盘盖住的高度，没有弹出时为 0；iOS 弹出系统菜单时报告的那一块不算。页面里用它，不直接读 `keyboardFrame()`。 */
export function keyboardHeight(): number {
  return typedKeyboard() || keyboardInSafeArea();
}

/** 页面底边让开键盘的内边距，放进 `style`；随键盘的系统动画一起动。 */
export function keyboardPadding() {
  return keyboardInSafeArea() || "env(keyboard-inset-height)";
}

/** 底部安全区，不含键盘。 */
export function bottomSafeArea(): number {
  return keyboardInSafeArea() > 0 ? 0 : safeArea().bottom;
}

/** 键盘弹出后剩下的高度放不下标题、输入框与操作区：先保证正在输入的内容看得见。 */
export function isCramped(): boolean {
  const height = keyboardHeight();
  return height > 0 && windowSize().height - safeArea().top - height < typingHeight * fontScale();
}

/** 系统字号大到行内左右两列要改成上下两行。 */
export function isLargeText(): boolean {
  return fontScale() >= stackedFontScale;
}

/** 自绘底部栏的高度，以及它到屏幕底边的距离。iOS 的标签栏由系统排版，见 `ios/TabDockFrame.ts`。 */
export const DOCK_HEIGHT = 56;
/** 自绘底部栏到屏幕两侧的距离：比列表的页边距多缩进一点，才像浮在内容上面。 */
export const DOCK_MARGIN = 20;
/** 手势条矮，栏直接贴着它的上沿；三键导航是一整排按钮，要隔开。 */
const GESTURE_BAR = 32;
export function dockOffset(): number {
  const bottom = bottomSafeArea();
  return bottom > GESTURE_BAR ? bottom + 8 : Math.max(16, bottom);
}

/** 底部栏占用的高度（含安全区、上方留白，以及 iOS 的传输胶囊）；滚动内容按它留出底部空白。有侧栏时没有底部栏。 */
export function dockInset(): number {
  if (hasRail()) return bottomSafeArea();
  return 12 + (platform.os === "ios" ? tabDockHeight() : dockOffset() + DOCK_HEIGHT);
}
