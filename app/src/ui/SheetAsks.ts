// 现在关闭会先被拦下（要先问，或要等主机答复）。由承载面板的一方或面板所在的页面给出，值跟着真实状态走。
// 只有 iOS 的系统面板用它：系统在下滑时就要知道能不能收起，等 `onClose` 再决定，面板已经不在屏幕上了。
import { context } from "nsh";

export const SheetAsks = context<() => boolean>(() => false);
