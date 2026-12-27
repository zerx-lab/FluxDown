// 点按弹出系统菜单时，iOS 也会报告一块键盘那么高的区域，菜单收起才撤回；长按菜单没有。
// 没有输入框在输入时来的「键盘」不算：底部栏不离场，操作区与面板不升高。
import { cleanup, effect, keyboardFrame, LayoutAnimation, platform, signal, untracked } from "nsh";

const focusedFields = signal(0);
/** 现在报告的键盘是菜单带出来的。 */
const fromMenu = signal(false);

if (platform.os === "ios") {
  let typing = false;
  effect(() => {
    const focused = focusedFields() > 0;
    const { height, duration } = keyboardFrame();
    // 输入框弹出的键盘算到收起为止；焦点会先离开。
    typing = height > 0 && (typing || focused);
    // 多行输入框先报键盘、后报焦点：晚一步让出的位置仍与键盘同步移动。
    if (typing && duration > 0 && untracked(fromMenu)) LayoutAnimation.configureNext({ duration, update: { type: "keyboard" } });
    fromMenu.set(height > 0 && !typing);
  });
}

/** 输入框的外框在组件体内调用；焦点进出时告诉它。 */
export function trackTyping(): (focused: boolean) => void {
  let inside = false;
  const mark = (focused: boolean) => {
    if (focused === inside) return;
    inside = focused;
    focusedFields.update((count) => count + (focused ? 1 : -1));
  };
  cleanup(() => mark(false));
  return mark;
}

/** 键盘盖住的高度，不算菜单带出来的。 */
export function typedKeyboard(): number {
  return fromMenu() ? 0 : keyboardFrame().height;
}

/** 底部内边距：离键盘 `rest`，没有键盘时离底边 `rest`；随键盘的系统动画一起动。 */
export function aboveKeyboard(rest: number): number | `calc(${string})` {
  return fromMenu() ? rest : `calc(env(keyboard-inset-height) + ${rest}px)`;
}
