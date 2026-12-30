// 键盘弹出、收起或窗口旋转后，把正在输入的内容重新露出来。
import { cleanup, computed, effect, keyboardFrame, platform, untracked, windowSize } from "nsh";
import { keyboardHeight } from "./env";

/** 报告的动画时长过后多久露出来。应用刚启动时第一次弹键盘会晚几百毫秒，所以再核对一次；已经露着就不会动。 */
const SETTLE_MS = [100, 700];

/**
 * 原位编辑时操作区该不该让开。用软键盘时跟着键盘，收起键盘就回来；用外接键盘时没有软键盘，输入期间一直让开。
 * `typing`：正在这一页里输入。
 */
export function createYielding(typing: () => boolean): () => boolean {
  const soft = computed<boolean>((was = false) => typing() && (was || keyboardHeight() > 0));
  return () => typing() && (keyboardHeight() > 0 || !soft());
}

/**
 * 在组件体内调用；`reveal` 把内容滚进可视区。
 * Android 的可视区跟着键盘逐帧变化，动画途中滚好的位置会被压回去：系统会带着输入框走，这里等动画结束再露。
 */
export function revealTyping(reveal: () => void): void {
  effect(() => {
    const height = keyboardHeight();
    windowSize();
    const { duration } = untracked(keyboardFrame);
    if (platform.os !== "android" || height === 0 || duration === 0) return reveal();
    const timers = SETTLE_MS.map((wait) => setTimeout(reveal, duration + wait));
    cleanup(() => timers.forEach(clearTimeout));
  });
}
