// 记录节点 → 根元素属性：盒子样式、状态样式、事件、焦点、动画、a11y。
import { type Accessor, cleanup, computed, context, effect, host, type Signal, signal, untracked, type ViewRef, type ViewStyle } from "nsh";
import { tooltip } from "../../ui";
import type { Motion, Node } from "../element";
import type { Frame } from "../components/registry";
import type { FocusHandle } from "../handles";
import type { Style } from "../style";
import { bubble, call, keyDown, keyUp, mouseDown, once, pointer, releasePress, signatureOf, type Touch } from "./events";
import { hasText, splitStyle } from "./text";
import { addWindowListener, pressInside, wantsWindowEvents, type WindowListener } from "./window_events";

/** 最近的 `group(name)` 祖先是否悬停。 */
export const Groups = context<ReadonlyMap<string, Accessor<boolean>>>(new Map());

/** 最近的持焦点容器收集当前选项：原生在选项上标 `aria_active_descendant()`，NSH 挂在容器上。 */
export const ActiveDescendant = context<Signal<ViewRef | null> | null>(null);

export interface FrameState {
  frame: Frame;
  hovered: Accessor<boolean>;
  /** 持焦点句柄的元素：提供给后代的当前选项。 */
  active: Signal<ViewRef | null> | undefined;
}

const ROLES: Record<string, string> = {
  check_box: "checkbox", text_input: "textbox", heading: "header", list_item: "listitem", menu_item: "menuitem",
  progress_indicator: "progressbar", radio_button: "radio", radio_group: "radiogroup", tab_list: "tablist",
  list_box: "listbox", list_box_option: "option", alert_dialog: "alertdialog", column_header: "columnheader",
  row_group: "rowgroup", search_input: "search", slider: "adjustable", spin_button: "spinbutton",
};

const CSS_PROPERTY: Record<string, string> = { opacity: "opacity", width: "width", height: "height", left: "left", top: "top" };

function motionStyle(motions: readonly Motion[] | undefined, loop: Accessor<boolean>): Style {
  const out: Style = {};
  if (!motions) return out;
  const properties: string[] = [];
  for (const m of motions) {
    switch (m.kind) {
      case "transition":
        properties.push(CSS_PROPERTY[m.property!]!);
        out.transitionDuration = m.duration;
        out.transitionDelay = m.delay;
        out.transitionTimingFunction = m.easing;
        break;
      case "spring": {
        // gpui 的 response 是周期（毫秒），damping 是阻尼比；换算为刚度与阻尼系数（质量 1）。
        const omega = (2 * Math.PI) / (Math.max(m.response as number, 1) / 1000);
        properties.push(CSS_PROPERTY[m.property!]!);
        out.transitionTimingFunction = `spring(${Math.round(omega * omega)}, ${Math.round(2 * (m.damping as number) * omega * 10) / 10})`;
        break;
      }
      case "loop":
        // NSH 只有内置关键帧：用过渡在两端之间往返。
        out[m.property!] = loop() ? m.to : m.from;
        properties.push(CSS_PROPERTY[m.property!]!);
        out.transitionDuration = m.duration;
        out.transitionTimingFunction = m.easing;
        break;
      case "spin":
        out.animationName = "spin";
        out.animationDuration = m.duration;
        out.animationIterationCount = "infinite";
        out.animationTimingFunction = "linear";
        break;
    }
  }
  if (properties.length) out.transitionProperty = properties.join(", ");
  return out;
}

const interactive = (node: Node) =>
  Object.keys(node.on).length > 0 || !!node.hover || !!node.active || !!node.focus || !!node.props.tooltip || !!node.props.track_focus || !!node.props.group;

/** 在绘制组件的 setup 里调用一次。组件的默认样式写在展开 `frame.style` 之前。 */
export function createFrame(node: Accessor<Node>): FrameState {
  const hovered = signal(false);
  const size = signal<{ width: number; height: number }>();
  const loop = signal(false);
  const groups = Groups();

  effect(() => {
    const running = (node().props.motion as Motion[] | undefined)?.find((m) => m.kind === "loop");
    if (!running) return;
    const flip = () => loop.update((v) => !v);
    const first = setTimeout(flip, 16);
    const id = setInterval(flip, running.duration as number);
    cleanup(() => {
      clearTimeout(first);
      clearInterval(id);
    });
  });
  const listener: WindowListener = { node, hovered };
  effect(() => {
    if (wantsWindowEvents(node())) cleanup(addWindowListener(listener));
  });
  const holder = ActiveDescendant();
  const active = untracked(() => node().props.track_focus) ? signal<ViewRef | null>(null) : undefined;
  const own = signal<ViewRef | null>(null);
  effect(() => {
    const view = own();
    if (!holder || !view || node().props.aria_active_descendant !== true) return;
    holder.set(view);
    cleanup(() => {
      if (untracked(holder) === view) holder.set(null);
    });
  });

  const style = computed(() => {
    const n = node();
    const out: Style = { ...splitStyle(n.style).box };
    for (const entry of n.groupHover ?? []) if (groups.get(entry.group)?.()) Object.assign(out, splitStyle(entry.style).box);
    Object.assign(out, motionStyle(n.props.motion as Motion[] | undefined, loop));
    if (out.position === "absolute" && !interactive(n)) out.pointerEvents = "box-none";
    // NSH 视图只有 visible / hidden；滚动由 Scroll 承担。
    delete out.overflowX;
    delete out.overflowY;
    if (n.style.overflowX === "hidden" || n.style.overflowY === "hidden" || n.style.overflowX === "clip" || n.style.overflowY === "clip")
      out.overflow = "hidden";
    return out as ViewStyle;
  });
  const state = (pick: (n: Node) => Style | undefined) =>
    computed(() => {
      const found = pick(node());
      return found ? (splitStyle(found).box as ViewStyle) : undefined;
    });
  const hoverStyle = state((n) => n.hover);
  const activeStyle = state((n) => n.active);
  const focusStyle = state((n) => n.focus);

  const ref = (view: ViewRef) => {
    const handle = node().props.track_focus as FocusHandle | undefined;
    handle?.attach(view);
    own.set(view);
  };
  /** 上次报给 `on_size_change` 的尺寸。 */
  let reported: { width: number; height: number } | undefined;

  const events = computed(() => {
    const n = node();
    const on = n.on;
    const out: Record<string, unknown> = {};
    const point = (e: Parameters<typeof pointer>[0]) => pointer(e, size());
    const needsHover = !!(on.on_hover || n.props.group || hasText(n.hover) || on.on_mouse_down_out);
    if (needsHover) {
      out.onMouseEnter = () => {
        hovered.set(true);
        if (node().on.on_hover) call(node(), "on_hover", node().on.on_hover!, true);
      };
      out.onMouseLeave = () => {
        hovered.set(false);
        if (node().on.on_hover) call(node(), "on_hover", node().on.on_hover!, false);
      };
    }
    const control = n.props.window_control_area;
    if (on.on_click || control === "close")
      out.onPress = (e: Parameters<typeof pointer>[0] & { clickCount: number }) => {
        if (control === "close" && once(`close@${signatureOf(e)}`)) host.post("fluxdown.close", null);
        bubble(node(), "on_click", { click_count: e.clickCount, ...point(e) }, signatureOf(e));
      };
    // 触摸事件沿整条视图链冒泡；`onPressDown` 只给最内层可按元素，祖先会收不到。
    if (on["on_mouse_down:left"]) {
      out.onTouchStart = (e: Touch) => mouseDown(node(), e, size());
      out.onTouchEnd = releasePress;
      out.onTouchCancel = releasePress;
    }
    if (on.on_mouse_down_out) out.onTouchStartCapture = () => pressInside(listener);
    if (on["on_mouse_down:right"])
      out.onContextMenu = (e: Parameters<typeof pointer>[0]) =>
        bubble(node(), "on_mouse_down:right", { button: "right", click_count: 1, ...point(e) }, signatureOf(e));
    // 中键与侧键只有“按下并松开”一个事件。
    if (on["on_mouse_down:middle"] || on["on_mouse_down:back"] || on["on_mouse_down:forward"])
      out.onAuxClick = (e: Parameters<typeof pointer>[0] & { button: string }) =>
        bubble(node(), `on_mouse_down:${e.button}`, { button: e.button, click_count: 1, ...point(e) }, signatureOf(e));
    if (Object.keys(on).some((k) => k.startsWith("on_mouse_up:")))
      out.onMouseUp = (e: Parameters<typeof pointer>[0] & { button: string | null }) => {
        const button = e.button ?? "left";
        bubble(node(), `on_mouse_up:${button}`, { button, click_count: 1, ...point(e) }, signatureOf(e));
      };
    if (on.on_mouse_move)
      out.onMouseMove = (e: Parameters<typeof pointer>[0] & { button: string | null }) =>
        bubble(node(), "on_mouse_move", { ...point(e), pressed_button: e.button ?? undefined }, signatureOf(e));
    if (on.on_scroll_wheel)
      out.onWheel = (e: Parameters<typeof pointer>[0] & { delta: { x: number; y: number }; deltaMode: string }) => {
        const lines = e.deltaMode === "lines";
        // gpui 的滚动增量向下滚时为负。
        const delta = { x: 0 - e.delta.x, y: 0 - e.delta.y };
        bubble(
          node(),
          "on_scroll_wheel",
          { delta: lines ? { x: delta.x * 20, y: delta.y * 20 } : delta, delta_lines: lines ? delta : undefined, touch_phase: "moved", ...point(e) },
          `${signatureOf(e)}:${e.delta.x},${e.delta.y}`,
        );
      };
    if (on.on_pinch)
      out.onPinch = (e: Parameters<typeof pointer>[0] & { delta: number; phase: "start" | "move" | "end" }) =>
        bubble(
          node(),
          "on_pinch",
          { delta: e.delta, phase: e.phase === "start" ? "started" : e.phase === "end" ? "ended" : "moved", ...point(e) },
          `${signatureOf(e)}:${e.delta}`,
        );
    const keyed = !!(on.on_key_down || n.props.key_context || Object.keys(on).some((k) => k.startsWith("on_action:")));
    if (keyed) out.onKeyDown = (e: Parameters<typeof keyDown>[1]) => keyDown(node(), e);
    if (on.on_key_up) out.onKeyUp = (e: Parameters<typeof keyUp>[1]) => keyUp(node(), e);
    if (on.on_modifiers_changed) {
      const changed = (e: { key: string; modifiers: Record<string, boolean>; timestamp?: number }) => {
        if (["Shift", "Control", "Alt", "Meta"].includes(e.key))
          bubble(node(), "on_modifiers_changed", { modifiers: e.modifiers, capslock: { on: false } }, `${e.timestamp ?? 0}:${e.key}`);
      };
      const down = out.onKeyDown as ((e: Parameters<typeof keyDown>[1]) => void) | undefined;
      out.onKeyDown = (e: Parameters<typeof keyDown>[1] & { key: string; modifiers: Record<string, boolean> }) => {
        down?.(e);
        changed(e);
      };
    }
    const focus = n.props.track_focus as FocusHandle | undefined;
    if (focus || n.props.aria_active_descendant === true) out.ref = ref;
    if (focus) {
      out.onFocus = () => focus.focused.set(true);
      out.onBlur = () => focus.focused.set(false);
    }
    if (active) out.accessibilityActiveDescendant = active();
    // 原生 `tab_stop(false)` 只退出 Tab 顺序、`focus()` 仍有效；NSH 分不开两者，持焦点句柄的元素一律可聚焦。
    if (focus || n.props.tab_index !== undefined || n.props.tab_stop !== undefined || keyed || on.on_key_up)
      out.focusable = focus !== undefined || n.props.tab_stop !== false;
    if (on.on_drop) {
      out.onFileDrop = (e: { uris: string[] }) => call(node(), "on_drop", node().on.on_drop!, { paths: e.uris });
      out.onDrop = (e: { value: unknown }) => {
        const paths = (e.value as { paths?: unknown } | null)?.paths;
        if (Array.isArray(paths)) call(node(), "on_drop", node().on.on_drop!, { paths });
      };
    }
    if (n.props.drag_paths) out.dragValue = { paths: n.props.drag_paths };
    if (on.on_click || on.on_mouse_move || on["on_mouse_down:left"] || on.on_size_change)
      out.onLayout = (e: { bounds: { size: { width: number; height: number } } }) => {
        const next = e.bounds.size;
        size.set(next);
        const handler = node().on.on_size_change;
        if (!handler || (reported?.width === next.width && reported.height === next.height)) return;
        reported = { width: next.width, height: next.height };
        call(node(), "on_size_change", handler, reported);
      };
    if (n.props.accessibility_label !== undefined) out.accessibilityLabel = String(n.props.accessibility_label);
    if (typeof n.props.role === "string") out.role = ROLES[n.props.role] ?? n.props.role.replace(/_/g, "");
    if (n.props.aria_selected !== undefined) out.accessibilityState = { selected: n.props.aria_selected === true };
    return out;
  });

  const frame: Frame = {
    get style() {
      return style();
    },
    get hoverStyle() {
      return hoverStyle();
    },
    get activeStyle() {
      return activeStyle();
    },
    get focusStyle() {
      return focusStyle();
    },
    get testID() {
      return node().key ?? undefined;
    },
    get tooltip() {
      const text = node().props.tooltip;
      return typeof text === "string" && text ? tooltip(text) : undefined;
    },
    get events() {
      return events();
    },
  };
  return { frame, hovered, active };
}
