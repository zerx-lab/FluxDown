// 原生按下时组件做、NSH 控件不做的两件事：`window.prevent_default()`（不夺走输入框焦点）与自带的
// `cx.stop_propagation()`（禁用控件、标签页吞掉按下）。铺一层透明子视图实现：`focusable={false}`
// 让浏览器保留焦点，触摸事件记录按下位置或截断祖先；它不可按，点按照常交给控件本身。
import { type Accessor, View } from "nsh";
import type { Node } from "../element";
import { propagation } from "../keymap";
import { bubble, releasePress, swallowPress, type Touch, touchPointer, touchSignature } from "./events";

/** 控件自己处理点击（`onChange` 不带指针）时，把指针点击补给祖先的 `on_click`。 */
export interface PointerPress {
  down(e: Touch): void;
  up(e: Touch): void;
  cancel(): void;
  /** 控件报告一次激活：先调自己的回调，它没有 `cx.stop_propagation()` 再冒泡；原生的键盘激活只触发控件自己。 */
  activate(own: () => void): void;
}

/** `silent` 为真时控件点按后什么都不报（已选中的单选项），改在抬起时补给祖先。 */
export function pointerPress(node: Accessor<Node>, silent?: () => boolean): PointerPress {
  let at: Touch | undefined;
  let released: number | undefined;
  const click = (): void => {
    const parent = node().parent;
    // 抬起后很快就该送达激活；过期的按下不认，免得随后的键盘激活被当成点击。
    if (at && parent && (released === undefined || Date.now() - released < 250))
      bubble(parent, "on_click", { click_count: 1, ...touchPointer(at, undefined) }, touchSignature(at));
  };
  return {
    down: (e) => {
      at = e;
      released = undefined;
    },
    up: (e) => {
      // 移开后松开不是点击。
      if (at && silent?.() && Math.hypot(e.pageX - at.pageX, e.pageY - at.pageY) < 10) click();
      released = Date.now();
    },
    cancel: () => {
      at = undefined;
    },
    activate: (own) => {
      propagation.stopped = false;
      own();
      if (!propagation.stopped) click();
      at = undefined;
    },
  };
}

/** 放在控件内部的最后：`keepFocus` 即原生 `prevent_default`，`swallow` 即原生 `stop_propagation`。 */
export function PressLayer(props: { node: Accessor<Node>; keepFocus?: boolean; swallow?: boolean; press?: PointerPress }) {
  return (
    <View
      focusable={props.keepFocus ? false : undefined}
      style={{ position: "absolute", top: 0, left: 0, right: 0, bottom: 0 }}
      onTouchStart={(e: Touch) => {
        if (props.swallow) swallowPress(props.node(), e);
        props.press?.down(e);
      }}
      onTouchEnd={(e: Touch) => {
        releasePress();
        props.press?.up(e);
      }}
      onTouchCancel={() => {
        releasePress();
        props.press?.cancel();
      }}
    />
  );
}
