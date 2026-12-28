// `on_window_mouse_move` / `on_window_mouse_up` / `on_mouse_down_out` 听整个窗口：
// 节点在这里登记，由视图根元素的事件统一派发。
import type { Accessor } from "nsh";
import type { Node } from "../element";
import { emit, once, pointer, signatureOf, type Touch, touchPointer, touchSignature } from "./events";

/** 一个元素实例的登记；节点每次重绘都换新，登记不换。 */
export interface WindowListener {
  node: Accessor<Node>;
  hovered: Accessor<boolean>;
}

const entries = new Set<WindowListener>();
/** 这次左键按下经过的 `on_mouse_down_out` 元素：按在它或它的后代上。 */
const pressedInside = new Set<WindowListener>();

export function wantsWindowEvents(node: Node): boolean {
  return Object.keys(node.on).some((k) => k === "on_mouse_down_out" || k === "on_window_mouse_move" || k.startsWith("on_window_mouse_up:"));
}

export function addWindowListener(listener: WindowListener): () => void {
  entries.add(listener);
  return () => entries.delete(listener);
}

/** 元素自己的捕获阶段触摸：这次按下在它里面（根的捕获阶段先于它）。 */
export function pressInside(listener: WindowListener): void {
  pressedInside.add(listener);
}

type Source = Parameters<typeof pointer>[0] & { button: string | null };

/** 最近一次经过插件界面的指针位置。 */
export const pointerPosition = { x: 0, y: 0 };

export const windowEvents = {
  /** 左键按下：`on_mouse_down_out` 按原生在按下时触发。整条触摸链派发完才知道按在谁里面。 */
  onTouchStartCapture(e: Touch): void {
    if (!entries.size || !once(`down-out@${touchSignature(e)}`)) return;
    pressedInside.clear();
    const payload = { button: "left", click_count: 1, ...touchPointer(e, undefined) };
    queueMicrotask(() => {
      for (const entry of entries) if (!pressedInside.has(entry)) emit(entry.node(), "on_mouse_down_out", payload);
    });
  },
  onMouseMove(e: Source): void {
    pointerPosition.x = e.pagePosition.x;
    pointerPosition.y = e.pagePosition.y;
    if (!entries.size || !once(`window-move@${signatureOf(e)}`)) return;
    const payload = { ...pointer(e, undefined), pressed_button: e.button ?? undefined };
    for (const entry of entries) emit(entry.node(), "on_window_mouse_move", payload);
  },
  onMouseUp(e: Source): void {
    if (!entries.size || !once(`window-up@${signatureOf(e)}`)) return;
    const button = e.button ?? "left";
    const payload = { button, click_count: 1, ...pointer(e, undefined) };
    for (const entry of entries) {
      const node = entry.node();
      emit(node, `on_window_mouse_up:${button}`, payload);
      // 右键与中键没有触摸事件，只能在松开时按指针位置判定。
      if (button !== "left" && !entry.hovered()) emit(node, "on_mouse_down_out", payload);
    }
  },
};
