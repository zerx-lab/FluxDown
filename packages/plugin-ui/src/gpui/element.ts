// 记录器，对应 gpui-shell 的 SpecArena：元素方法只登记数据，不接触渲染 API。
import { applyNullary, applyParam, NULLARY_STYLES, PARAM_STYLES, type Style, unknownMessage } from "./style";
import { type Entity, isEntity, isFocusHandle, isScrollHandle } from "./handles";
import { currentCall, run } from "./scope";
import type { ViewEntity } from "./view";

export const MAX_DESCRIPTION_DEPTH = 64;

export type Listener = (...args: never[]) => void;

export interface Motion {
  kind: "transition" | "loop" | "spring" | "spin" | "frames";
  property?: string;
  [key: string]: unknown;
}

export interface Node {
  kind: string;
  /** 构造器或 `id()` 给出的标识。 */
  key: string | null;
  /** 所属渲染轮次；元素只能挂到同一轮里的元素上。 */
  pass: number;
  /** 记录它的那次调用：元素上的回调晚于该调用执行时沿用它的 `cx`。 */
  call: number;
  style: Style;
  hover?: Style;
  active?: Style;
  focus?: Style;
  groupHover?: { group: string; style: Style }[];
  /** `range_style` / `cell_style` 等组件部件样式。 */
  parts?: Record<string, Style>;
  props: Record<string, unknown>;
  on: Record<string, Listener>;
  slots: Record<string, Node[]>;
  kids: Node[];
  parent: Node | null;
  /** 已交给只收一个元素的方法（状态样式、具名插槽）。 */
  claimed: boolean;
  height: number;
  /** 渲染出这棵树的视图，只标在根上。 */
  owner?: ViewEntity;
}

// 渲染轮次：每次渲染视图、浮层或虚拟列表行都是新的一轮。
let pass = 0;
let lastPass = 0;
export function inPass<T>(body: () => T): T {
  const previous = pass;
  pass = ++lastPass;
  try {
    return body();
  } finally {
    pass = previous;
  }
}

export function blank(kind: string, key: string | null = null): Node {
  return { kind, key, pass, call: currentCall(), style: {}, props: {}, on: {}, slots: {}, kids: [], parent: null, claimed: false, height: 0 };
}

/**
 * 执行渲染之后才调用的元素回调（虚拟行、单元格、行数据、外观回调）：阶段是 layout，
 * 记录元素那次调用的 `cx` 在回调内继续有效（gpui-shell 的 `scope::adopt`）。
 */
export const inLayout = <T>(node: Node, body: () => T): T => run("layout", body, node.call);

function viewNode(entity: Entity): Node {
  if (entity.gone) throw new TypeError("this Entity has been released and can no longer be mounted");
  const view = blank("#view");
  view.props.entity = entity;
  return view;
}

const nodes = new WeakMap<object, Node>();
export const unwrap = (value: unknown): Node | undefined => (typeof value === "object" && value !== null ? nodes.get(value) : undefined);

const CLAIMED =
  "this element was given to a method that takes one — a state style's declarations, or a named slot such as content — and cannot also be added to the tree";

function adopt(parent: Node, child: Node): void {
  if (child === parent) throw new Error("an element cannot be added to itself");
  if (child.pass !== parent.pass)
    throw new Error("this element belongs to a previous render pass; elements are single-use values and must be rebuilt each time render runs");
  if (child.claimed) throw new Error(CLAIMED);
  if (child.parent) throw new Error(`element \`${child.kind}\` was already added to a parent; elements are single-use values`);
  let depth = 0;
  for (let node: Node | null = parent; node; node = node.parent) {
    if (node === child) throw new Error("an element cannot be placed inside itself or inside an element it contains");
    depth++;
  }
  if (depth + child.height > MAX_DESCRIPTION_DEPTH)
    throw new Error(
      `this element would nest the description more than ${MAX_DESCRIPTION_DEPTH} levels deep; elements, filled slots and component element arguments may nest at most ${MAX_DESCRIPTION_DEPTH} levels`,
    );
  child.parent = parent;
  let height = child.height;
  for (let node: Node | null = parent; node && node.height <= height; node = node.parent) node.height = ++height;
}

export function text(value: string): Node {
  const node = blank("#text");
  node.props.text = value;
  return node;
}

function childNode(value: unknown): Node {
  const node = unwrap(value);
  if (node) return node;
  if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") return text(String(value));
  if (isEntity(value)) return viewNode(value);
  throw new TypeError("child(value) expects an element, a string, or an entity from cx.new(Class, props)");
}

function fn<T>(value: T, method: string): T {
  if (typeof value !== "function") throw new TypeError(`${method} expects a function`);
  return value;
}

function finite(value: unknown, name: string, min: number, exclusive = false): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value < min || (exclusive && value === min))
    throw new TypeError(`${name} must be a finite ${exclusive ? "positive" : "non-negative"} number`);
  return value;
}

function duration(value: unknown, name: string): number {
  const ms = finite(value, name, 0);
  if (ms > 86_400_000) throw new RangeError(`${name} must not exceed 86400000 milliseconds`);
  return ms;
}

function oneOf(value: unknown, allowed: readonly string[], message: string): string {
  const text = String(value);
  if (!allowed.includes(text)) throw new TypeError(`${message}; got ${JSON.stringify(text)}`);
  return text;
}

const MOTION_PROPERTIES = ["opacity", "width", "height", "left", "top"];
const EASINGS = ["linear", "ease-in", "ease-out", "ease-in-out"];
export const ANCHORS = [
  "top_left", "top_right", "bottom_left", "bottom_right", "top_center", "bottom_center", "left_center", "right_center",
];
const BUTTONS = ["left", "right", "middle", "back", "forward"];

const motionProperty = (value: unknown, method: string) =>
  oneOf(value, MOTION_PROPERTIES, `${method}(property, policy) supports opacity, width, height, left or top`);

/** 只登记值、由渲染器或组件解释的行为。 */
const VALUE_BEHAVIORS = [
  "disabled", "selectable", "scrollable", "selected", "checked", "accessibility_label", "role", "aria_selected",
  "aria_active_descendant", "window_control_area", "tab_index", "tab_stop", "href", "keep_mounted", "aria_level",
  "viewport_from_layout", "controls_right", "set_position", "pressed", "start", "value", "indeterminate", "row_count",
  "column_count", "open", "default_open", "overlay_closable", "with_item_to_measure_index", "with_follow_mode", "tooltip",
] as const;

/** 事件方法；处理器签名见 `types/desktop.d.ts`。 */
const EVENTS = [
  "on_click", "on_link_click", "on_mouse_move", "on_window_mouse_move", "on_hover", "on_key_down", "on_key_up",
  "on_modifiers_changed", "on_mouse_down_out", "on_drop", "on_scroll_wheel", "on_pinch", "on_item_click",
  "on_item_secondary_click", "on_visible_range_change", "on_change", "on_token_click", "on_token_hover",
  "on_open_change", "on_confirm", "on_dismiss", "on_step", "on_resize", "on_size_change", "token",
] as const;

const SLOTS = ["content", "trigger", "input", "decrement_button", "increment_button", "image", "fallback", "header", "footer", "panel"];
const PART_STYLES = ["range_style", "cell_style", "cell_active_style", "caret_style"];
const SCROLL_AXES: Record<string, readonly string[]> = {
  overflow_scroll: ["overflowX", "overflowY"],
  overflow_x_scroll: ["overflowX"],
  overflow_y_scroll: ["overflowY"],
  overflow_scrollbar: ["overflowX", "overflowY"],
  overflow_x_scrollbar: ["overflowX"],
  overflow_y_scrollbar: ["overflowY"],
};
const DOCK_COMMANDS = ["select_tab", "close_panel", "toggle_zoom", "drag_tab", "drop_tab", "toggle_dock", "resize_dock"];

export class Element {
  declare readonly node: Node;
  constructor(node: Node) {
    this.node = node;
    nodes.set(this, node);
  }

  child(value: unknown): this {
    const child = childNode(value);
    adopt(this.node, child);
    this.node.kids.push(child);
    return this;
  }
  children(values: Iterable<unknown>): this {
    for (const value of values) this.child(value);
    return this;
  }
  map<T>(transform: (element: this) => T): T {
    return transform(this);
  }
  when(condition: unknown, branch: (element: this) => this): this {
    if (!condition) return this;
    const produced = branch(this);
    if (produced === undefined || produced === null) throw new Error("when(...) must return the element");
    return produced;
  }
  id(name: unknown): this {
    this.node.key = String(name);
    return this;
  }
  group(name: unknown): this {
    this.node.props.group = String(name);
    return this;
  }
  group_hover(group: unknown, declare: (element: Element) => unknown): this {
    if (typeof group !== "string" || group.length === 0)
      throw new TypeError("group_hover(group, declare) expects the group's name first, as a non-empty string");
    if (typeof declare !== "function")
      throw new TypeError("group_hover(group, declare) expects a function second; it receives the element to style");
    (this.node.groupHover ??= []).push({ group, style: declared(declare) });
    return this;
  }
  hover(declare: (element: Element) => unknown): this {
    this.node.hover = declared(fn(declare, "hover(declare)"));
    return this;
  }
  active(declare: (element: Element) => unknown): this {
    this.node.active = declared(fn(declare, "active(declare)"));
    return this;
  }
  focus(declare: (element: Element) => unknown): this {
    this.node.focus = declared(fn(declare, "focus(declare)"));
    return this;
  }
  key_context(context: unknown): this {
    this.node.props.key_context = String(context);
    return this;
  }
  on_action(action: unknown, handler: Listener): this {
    this.node.on[`on_action:${String(action)}`] = fn(handler, "on_action(action, handler)");
    return this;
  }
  on_mouse_down(button: unknown, handler: Listener): this {
    this.node.on[`on_mouse_down:${oneOf(button, BUTTONS, "on_mouse_down(button, handler): button must be left, right, middle, back or forward")}`] =
      fn(handler, "on_mouse_down(button, handler)");
    return this;
  }
  on_mouse_up(button: unknown, handler: Listener): this {
    this.node.on[`on_mouse_up:${oneOf(button, BUTTONS, "on_mouse_up(button, handler): button must be left, right, middle, back or forward")}`] =
      fn(handler, "on_mouse_up(button, handler)");
    return this;
  }
  on_window_mouse_up(button: unknown, handler: Listener): this {
    this.node.on[`on_window_mouse_up:${oneOf(button, BUTTONS, "on_window_mouse_up(button, handler): button must be left, right, middle, back or forward")}`] =
      fn(handler, "on_window_mouse_up(button, handler)");
    return this;
  }
  drag_paths(paths: unknown): this {
    if (!Array.isArray(paths)) throw new TypeError("drag_paths(paths) expects an array of path strings");
    this.node.props.drag_paths = paths.map(String);
    return this;
  }
  track_focus(handle: unknown): this {
    if (!isFocusHandle(handle))
      throw new TypeError("track_focus(handle) expects a FocusHandle from cx.focus_handle(), not a name or an element");
    this.node.props.track_focus = handle;
    return this;
  }
  content_focus_handle(handle: unknown): this {
    if (!isFocusHandle(handle))
      throw new TypeError("content_focus_handle(handle) expects a FocusHandle from cx.focus_handle(), not a name or an element");
    this.node.props.content_focus_handle = handle;
    return this;
  }
  track_scroll(handle: unknown): this {
    if (!isScrollHandle(handle))
      throw new TypeError("track_scroll(handle) expects a VirtualListScrollHandle from VirtualListScrollHandle.new()");
    this.node.props.track_scroll = handle;
    return this;
  }
  transition(property: unknown, options?: number | { duration?: number; delay?: number; easing?: string }): this {
    const name = motionProperty(property, "transition");
    const policy = typeof options === "number" ? { duration: options } : (options ?? {});
    motion(this.node, {
      kind: "transition",
      property: name,
      duration: duration(policy.duration ?? 0, "transition duration"),
      delay: duration(policy.delay ?? 0, "transition delay"),
      easing: oneOf(policy.easing ?? "ease-out", EASINGS, "transition easing must be linear, ease-in, ease-out or ease-in-out"),
    });
    return this;
  }
  loop(property: unknown, options?: { from?: number; to?: number; duration?: number; easing?: string }): this {
    const name = motionProperty(property, "loop");
    const policy = options ?? {};
    if (!Number.isFinite(policy.from) || !Number.isFinite(policy.to))
      throw new TypeError("loop(property, policy) needs finite numbers for from and to");
    motion(this.node, {
      kind: "loop",
      property: name,
      from: policy.from,
      to: policy.to,
      duration: finite(policy.duration, "loop duration", 0, true),
      easing: oneOf(policy.easing ?? "ease-in-out", EASINGS, "loop easing must be linear, ease-in, ease-out or ease-in-out"),
    });
    return this;
  }
  spring(property: unknown, options?: { response?: number; damping?: number; epsilon?: number }): this {
    const name = motionProperty(property, "spring");
    motion(this.node, {
      kind: "spring",
      property: name,
      response: duration(options?.response ?? 250, "spring response"),
      damping: finite(options?.damping ?? 1, "spring damping", 0),
      epsilon: finite(options?.epsilon ?? 0.001, "spring epsilon", 0, true),
    });
    return this;
  }
  spin(period: unknown): this {
    const ms = finite(period, "spin duration", 0, true);
    if (ms < 100) throw new RangeError("spin duration must be at least 100 milliseconds");
    motion(this.node, { kind: "spin", duration: ms });
    return this;
  }
  frames(list: unknown, interval: unknown): this {
    if (!Array.isArray(list) || list.length === 0 || !list.every((s) => typeof s === "string"))
      throw new TypeError("frames(list, interval) expects a non-empty array of strings");
    const step = finite(interval, "frames interval", 0, true);
    if (step < 16) throw new RangeError("frames interval must be at least 16 milliseconds");
    motion(this.node, { kind: "frames", list, interval: step });
    return this;
  }
  axis(value: unknown): this {
    this.node.props.axis = oneOf(value, ["horizontal", "vertical"], "axis(value) must be horizontal or vertical");
    return this;
  }
  mode(value: unknown): this {
    this.node.props.mode = oneOf(value, ["scrolling", "hover", "always"], "mode(value) must be scrolling, hover or always");
    return this;
  }
  scroll_size(width: unknown, height: unknown): this {
    this.node.props.scroll_size = [finite(width, "scroll_size width", 0), finite(height, "scroll_size height", 0)];
    return this;
  }
  size_range(min: unknown, max?: unknown): this {
    this.node.props.size_range = [finite(min, "size_range min", 0), max === undefined || max === null ? null : finite(max, "size_range max", 0)];
    return this;
  }
  anchor(value: unknown): this {
    this.node.props.anchor = oneOf(value, ANCHORS, `anchor(value) must be one of ${ANCHORS.join(", ")}`);
    return this;
  }
  mouse_button(value: unknown): this {
    this.node.props.mouse_button = oneOf(value, BUTTONS, "mouse_button(value) must be left, right, middle, back or forward");
    return this;
  }
  frame_budget(ms: unknown): this {
    this.node.props.frame_budget = finite(ms, "frame_budget", 0, true);
    return this;
  }
  open_delay(ms: unknown): this {
    this.node.props.open_delay = duration(ms, "open_delay");
    return this;
  }
  close_delay(ms: unknown): this {
    this.node.props.close_delay = duration(ms, "close_delay");
    return this;
  }
}

function motion(node: Node, next: Motion): void {
  ((node.props.motion ??= []) as Motion[]).push(next);
}

/** 在脱离树的元素上收集状态样式。 */
function declared(declare: (element: Element) => unknown): Style {
  const target = new Element(blank("div"));
  target.node.claimed = true;
  declare(target);
  return target.node.style;
}

type Method = (this: Element, ...args: unknown[]) => Element;
const proto = Element.prototype as unknown as Record<string, Method>;
const method = (name: string, body: Method) => {
  proto[name] = body;
};

for (const [name, index] of Object.entries(NULLARY_STYLES))
  method(name, function () {
    applyNullary(index, this.node.style);
    return this;
  });
for (const name of PARAM_STYLES)
  method(name, function (value) {
    applyParam(name, value, this.node.style);
    return this;
  });
for (const name of VALUE_BEHAVIORS)
  method(name, function (value) {
    this.node.props[name] = value === undefined ? true : value;
    return this;
  });
for (const name of EVENTS)
  method(name, function (handler) {
    this.node.on[name] = fn(handler as Listener, `${name}(handler)`);
    return this;
  });
for (const name of SLOTS)
  method(name, function (element) {
    fill(this.node, name, element);
    return this;
  });
for (const name of PART_STYLES)
  method(name, function (declare) {
    (this.node.parts ??= {})[name] = declared(fn(declare as (element: Element) => unknown, `${name}(declare)`));
    return this;
  });
for (const [name, axes] of Object.entries(SCROLL_AXES))
  method(name, function () {
    for (const axis of axes) this.node.style[axis] = "scroll";
    if (name.endsWith("scrollbar")) this.node.props.scrollbar = true;
    return this;
  });
for (const name of DOCK_COMMANDS)
  method(name, function (...args) {
    this.node.props[name] = args;
    return this;
  });

/** 把元素放进具名插槽（不进子节点列表）。 */
export function fill(node: Node, name: string, element: unknown): void {
  const child = unwrap(element);
  if (!child) throw new TypeError(`${name}(element) expects an element`);
  adopt(node, child);
  child.claimed = true;
  (node.slots[name] ??= []).push(child);
}

// 拼错的方法名与源码一样报错并给出近似名。挂在原型链末端，命中的方法零开销。
Object.setPrototypeOf(
  Element.prototype,
  new Proxy(Object.create(Object.prototype) as object, {
    get(target, name, receiver) {
      if (typeof name !== "string" || name.startsWith("__") || name === "then" || name === "toJSON" || name in target)
        return Reflect.get(target, name, receiver) as unknown;
      return () => {
        throw new Error(unknownMessage(name));
      };
    },
  }),
);

/** 渲染回调的返回值必须是本轮记录的元素。 */
export function rootNode(value: unknown): Node {
  if (typeof value === "string") return text(value);
  if (isEntity(value)) return viewNode(value);
  const node = unwrap(value);
  if (!node) throw new TypeError("render(cx) must return an element, an entity or a string");
  if (node.parent || node.claimed) throw new Error(`element \`${node.kind}\` was already added to a parent; elements are single-use values`);
  return node;
}
