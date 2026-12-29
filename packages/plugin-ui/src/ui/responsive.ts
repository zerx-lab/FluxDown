// 控件按触屏与窄屏调整用的判断。只影响手机、平板（含其上的浏览器）和放不下的布局，
// 桌面与网页（鼠标）的外观、尺寸不变。
import { horizontalSizeClass, platform } from "nsh";
import { theme } from "./theme";

/** 触控目标下限。 */
export const TOUCH_TARGET = 44;

/** 触屏设备：手机、平板，含其上的浏览器（NSH 只把带鼠标的浏览器当桌面，与宽度无关）。 */
export const touch = (): boolean => !platform.desktop;

/** 可用宽度小于 600。 */
export const compact = (): boolean => horizontalSizeClass() === "compact";

/** 可点控件的高度：触屏上不低于 `TOUCH_TARGET`。 */
export const controlHeight = (): number => (touch() ? Math.max(TOUCH_TARGET, theme().control) : theme().control);
