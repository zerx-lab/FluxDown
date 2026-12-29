// NSH 事件 -> 脚本回调。gpui 的鼠标与键盘事件冒泡；这里由最内层节点沿记录树逐级派发，
// 因此 `cx.stop_propagation()` 生效，且原生层再冒泡也不会重复触发。子视图的根节点接在承载它的
// `#view` 节点上（`view_root.tsx`），整条链跨视图向上。
import { prefetchClipboard } from "../clipboard";
import { callContext } from "../context";
import type { Listener, Node } from "../element";
import { actionsFor, type KeyPayload, keyPayload, modifiers, type Modifiers, propagation } from "../keymap";
import { report, run } from "../scope";
import type { ViewEntity } from "../view";

export interface Point {
  x: number;
  y: number;
}
export interface Bounds extends Point {
  width: number;
  height: number;
}

/** 节点所在的视图：最近的带 `owner` 的节点（子视图的根还接着父视图的链）。 */
export function ownerOf(node: Node): ViewEntity | null {
  for (let at: Node | null = node; at; at = at.parent) if (at.owner) return at.owner;
  return null;
}

/** 在事件阶段调用脚本处理器：`handler(...args, cx)`。 */
export function call(node: Node, label: string, handler: Listener, ...args: unknown[]): unknown {
  try {
    return run("event", () => (handler as (...a: unknown[]) => unknown)(...args, callContext(ownerOf(node))));
  } catch (error) {
    report(label, error);
    return undefined;
  }
}

/** 不挂在节点上的监听（状态对象的 `on`）。 */
export function emitTo(owner: ViewEntity | null, label: string, handler: Listener, ...args: unknown[]): void {
  try {
    run("event", () => (handler as (...a: unknown[]) => unknown)(...args, callContext(owner)));
  } catch (error) {
    report(label, error);
  }
}

/** 节点自身的单个事件（不冒泡）。 */
export function emit(node: Node, name: string, ...args: unknown[]): boolean {
  const handler = node.on[name];
  if (!handler) return false;
  call(node, name, handler, ...args);
  return true;
}

const seen = new Set<string>();

/** 同一原生事件只处理一次。 */
export function once(signature: string): boolean {
  if (seen.has(signature)) return false;
  seen.add(signature);
  setTimeout(() => seen.delete(signature), 0);
  return true;
}

const MOUSE_DOWN = "on_mouse_down:left";

/**
 * 按下在某层被截断（`cx.stop_propagation()`，或控件自带的 `stop_propagation`）时那一层的深度（根为 0）。
 * 原生里比它浅的祖先收不到按下，也就记不下这次点击。0 即未截断。
 */
let barrier = 0;

function depthOf(node: Node): number {
  let depth = 0;
  for (let at = node.parent; at; at = at.parent) depth++;
  return depth;
}

/** 从 `node` 起向上派发，直到根或被 `cx.stop_propagation()` 截断。 */
export function bubble(node: Node, name: string, payload: unknown, signature: string): void {
  if (!once(`${name}@${signature}`)) return;
  const click = name === "on_click";
  // 被截断层以上的祖先收不到这次按下与点击。
  const guarded = click || name === MOUSE_DOWN;
  let depth = guarded && barrier ? depthOf(node) : 0;
  propagation.stopped = false;
  for (let at: Node | null = node; at && !propagation.stopped; at = at.parent) {
    if (guarded && barrier && depth-- < barrier) break;
    // 禁用的元素不挂 `on_click`，祖先的照常（`materialize.rs`）。
    if (click && at.props.disabled === true) continue;
    emit(at, name, payload);
    if (propagation.stopped && name === MOUSE_DOWN) barrier = depthOf(at);
  }
  if (click) barrier = 0;
}

/** 触摸事件里用到的字段。触摸事件沿整条视图链冒泡；`onPressDown` 只给最内层可按元素。 */
export interface Touch {
  pageX: number;
  pageY: number;
  locationX: number;
  locationY: number;
  modifiers?: Partial<Modifiers>;
  timestamp?: number;
}

export const touchSignature = (e: Touch): string => `${e.pageX},${e.pageY}`;

let lastDown = { time: -Infinity, x: 0, y: 0, count: 0 };

/** gpui 的 `click_count`：双击间隔内原地的连续按下递增。同一次按下（时间戳相同）只计一次。 */
function clickCount(e: Touch): number {
  const time = e.timestamp ?? 0;
  if (time !== lastDown.time) {
    const repeat = time - lastDown.time < 500 && Math.abs(e.pageX - lastDown.x) < 4 && Math.abs(e.pageY - lastDown.y) < 4;
    lastDown = { time, x: e.pageX, y: e.pageY, count: repeat ? lastDown.count + 1 : 1 };
  }
  return lastDown.count;
}

export function touchPointer(e: Touch, size: { width: number; height: number } | undefined) {
  return pointer({ position: { x: e.locationX, y: e.locationY }, pagePosition: { x: e.pageX, y: e.pageY }, modifiers: e.modifiers }, size);
}

/** 左键按下（`on_mouse_down`）。 */
export function mouseDown(node: Node, e: Touch, size: { width: number; height: number } | undefined): void {
  prefetchClipboard();
  bubble(node, MOUSE_DOWN, { button: "left", click_count: clickCount(e), ...touchPointer(e, size) }, touchSignature(e));
}

/** 控件自己吞掉按下（禁用的按钮与开关、加载中的按钮、标签页）：祖先收不到这次的按下与点击。 */
export function swallowPress(node: Node, e: Touch): void {
  if (once(`${MOUSE_DOWN}@${touchSignature(e)}`)) barrier = depthOf(node);
}

/** 手指或按键抬起：点击在同一轮事件里送达，之后解除截断（拖出去松开则没有点击）。 */
export function releasePress(): void {
  if (barrier) setTimeout(() => (barrier = 0), 0);
}

interface PointerSource {
  position: Point;
  pagePosition: Point;
  modifiers?: Partial<Modifiers>;
}

/** 事件里的坐标：gpui 的 `position` 是窗口坐标，`local_position` 相对元素。 */
export function pointer(e: PointerSource, size: { width: number; height: number } | undefined) {
  return {
    position: { x: e.pagePosition.x, y: e.pagePosition.y },
    local_position: { x: e.position.x, y: e.position.y },
    bounds: {
      x: e.pagePosition.x - e.position.x,
      y: e.pagePosition.y - e.position.y,
      width: size?.width ?? 0,
      height: size?.height ?? 0,
    },
    modifiers: modifiers(e.modifiers),
  };
}

export const signatureOf = (e: PointerSource): string => `${e.pagePosition.x},${e.pagePosition.y}`;

/** 按键：先按绑定表逐个派发动作（动作默认停止传播），没有被处理才派发 `on_key_down`。 */
export function dispatchKey(node: Node, payload: KeyPayload, stamp: string): void {
  prefetchClipboard();
  const signature = `${stamp}:${payload.keystroke}`;
  if (!once(`key@${signature}`)) return;
  for (const action of actionsFor(node, payload.keystroke)) if (dispatchAction(node, action)) return;
  bubble(node, "on_key_down", payload, signature);
}

export function keyDown(node: Node, e: Parameters<typeof keyPayload>[0] & { timestamp?: number }): void {
  dispatchKey(node, keyPayload(e), String(e.timestamp ?? 0));
}

export function keyUp(node: Node, e: Parameters<typeof keyPayload>[0] & { timestamp?: number }): void {
  const payload = keyPayload(e);
  bubble(node, "on_key_up", payload, `${e.timestamp ?? 0}:${payload.keystroke}`);
}

/**
 * 沿 `node` 向上找 `on_action`；处理后默认停止，`cx.propagate()` 才继续。
 * 返回 `null`：链上没有处理器；`false`：处理器全都放行了；`true`：已处理。
 */
export function dispatchAction(node: Node, action: string): boolean | null {
  let outcome: boolean | null = null;
  for (let at: Node | null = node; at && !outcome; at = at.parent) {
    propagation.stopped = true;
    if (emit(at, `on_action:${action}`, { action })) outcome = propagation.stopped;
  }
  propagation.stopped = false;
  return outcome;
}
