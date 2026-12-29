// 手机应用里的宿主（不含手机浏览器）：画面宽度可以跟着内容加宽，见 `App.tsx`。
import { platform } from "nsh";

export const phone: boolean = platform.os === "ios" || platform.os === "android";
