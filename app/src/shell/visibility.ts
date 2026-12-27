// 应用是否看得见。外壳的 `lifecycle` 事件驱动；不可见时页面停止派生计算。
import { signal } from "nsh";

export const appVisible = signal(true);
