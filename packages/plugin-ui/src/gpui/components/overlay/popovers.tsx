// Popover / HoverCard（带外观与无样式两种）与 gpui-base 的 Popup。
// 定位、靠边翻转、点外关闭、Escape 与焦点归还都由 `nsh/base` 负责。
import { computed, effect, Scroll, signal, View, type ViewRef, type ViewStyle } from "nsh";
import { HoverCard as BaseHoverCard, Popover as BasePopover } from "nsh/base";
import { type Element, fill, type Node } from "../../element";
import type { FocusHandle } from "../../handles";
import { Slot } from "../../render/draw";
import { call } from "../../render/events";
import { component, type DrawProps, elementId, type Method, provide } from "../registry";
import { bodySize } from "../../theme";
import { Broken, Face, flag, noChildren, nonEmpty, on, popup, popupInk, refuse } from "./common";

/** gpui 的锚点是弹层贴向触发处的那个角。 */
const ANCHORS = {
  top_left: { placement: "bottom", align: "start" },
  top_center: { placement: "bottom", align: "center" },
  top_right: { placement: "bottom", align: "end" },
  bottom_left: { placement: "top", align: "start" },
  bottom_center: { placement: "top", align: "center" },
  bottom_right: { placement: "top", align: "end" },
  left_center: { placement: "right", align: "center" },
  right_center: { placement: "left", align: "center" },
} as const;
type AnchorName = keyof typeof ANCHORS;

const anchorOf = (node: Node, fallback: AnchorName) => ANCHORS[(node.props.anchor as AnchorName | undefined) ?? fallback];
const surface = (): ViewStyle => ({ ...popup(), padding: 12, flexDirection: "column", maxHeight: 420 });
const BARE: ViewStyle = { maxWidth: "100%", flexDirection: "column" };

function changed(node: Node, api: string, open: boolean): void {
  const handler = node.on.on_open_change;
  if (handler) call(node, `${api}.on_open_change`, handler, open);
}

/** 受控时开合听脚本的，否则自己记着（初值 `default_open`）。 */
function useOpen(props: DrawProps, api: string) {
  const own = signal(props.node().props.default_open === true);
  const open = computed(() => (props.node().props.open as boolean | undefined) ?? own());
  const set = (next: boolean) => {
    if (next === open()) return;
    own.set(next);
    changed(props.node(), api, next);
  };
  return { open, set };
}

/** 内容超高时在弹层内滚动。 */
const slot = (props: DrawProps, name: string) => (
  <Scroll style={{ flexShrink: 1, minHeight: 0 }}>
    <Slot node={props.node} name={name} ink={() => ({ ...popupInk(), fontSize: bodySize() })} />
  </Scroll>
);

// ---- Popover。

function PopoverView(props: DrawProps & { styled: boolean }) {
  const p = () => props.node().props;
  const api = props.styled ? "Popover" : "base.Popover";
  const { open, set } = useOpen(props, api);
  const ready = () => (props.styled ? props.node().slots.content !== undefined : props.node().slots.trigger !== undefined);
  const side = () => anchorOf(props.node(), "top_left");
  /** 非主键打开：原语只认主键，改由自己接按下事件，弹层锚到触发处。 */
  const button = () => (p().mouse_button as string | undefined) ?? "left";
  let ref: ViewRef | undefined;
  const anchored = signal<ViewRef | null>(null);
  const trigger = () => (
    <If when={props.styled} else={<Slot node={props.node} name="trigger" ink={props.ink} />}>
      <Face ink={props.ink} variant="ghost" testID={props.node().key ?? undefined} label={p().label as string} selected={open()} />
    </If>
  );
  const appearance = () => (props.styled && p().appearance !== false ? surface() : BARE);
  // 脚本把按钮当触发处时，原生按下被按钮拿走；点击沿记录树冒泡到触发处根节点，在这里开合。
  effect(() => {
    const root = props.styled ? undefined : props.node().slots.trigger?.[0];
    if (!root) return;
    const own = root.on.on_click as ((...args: unknown[]) => void) | undefined;
    root.on.on_click = ((...args: unknown[]) => {
      own?.(...args);
      set(!open());
    }) as Node["on"][string];
  });
  /** `track_focus` 指名打开时接键盘的元素。 */
  const focusTracked = () => (p().track_focus as FocusHandle | undefined)?.focus();
  return (
    <View {...props.frame.events} testID={props.styled ? undefined : props.frame.testID} style={{ flexDirection: "row", flexShrink: 1, minWidth: 0, ...props.frame.style }}>
      <If when={ready()} else={<If when={props.styled}><Broken ink={props.ink} message="Popover requires content(element)" /></If>}>
        <If
          when={button() === "left"}
          else={
            <>
              <View
                ref={(view: ViewRef) => {
                  ref = view;
                }}
                onContextMenu={() => {
                  if (button() !== "right") return;
                  anchored.set(ref ?? null);
                  set(!open());
                }}
                onAuxClick={(e: { button: string }) => {
                  if (button() === "right" || e.button !== button()) return;
                  anchored.set(ref ?? null);
                  set(!open());
                }}
              >
                {trigger()}
              </View>
              <BasePopover
                open={open()}
                onOpen={focusTracked}
                anchor={anchored()}
                placement={side().placement}
                align={side().align}
                margin={8}
                offset={4}
                closeOnPressOutside={p().overlay_closable !== false}
                popupStyle={appearance()}
                onOpenChange={(e) => set(e.open)}
              >
                {slot(props, "content")}
              </BasePopover>
            </>
          }
        >
          <BasePopover
            open={open()}
            onOpen={focusTracked}
            placement={side().placement}
            align={side().align}
            margin={8}
            offset={4}
            closeOnPressOutside={p().overlay_closable !== false}
            popupStyle={appearance()}
            onOpenChange={(e) => set(e.open)}
            trigger={<View style={{ flexDirection: "row", minWidth: 0 }}>{trigger()}</View>}
          >
            {slot(props, "content")}
          </BasePopover>
        </If>
      </If>
    </View>
  );
}

// ---- HoverCard。

function HoverCardView(props: DrawProps & { styled: boolean }) {
  const p = () => props.node().props;
  const api = props.styled ? "HoverCard" : "base.HoverCard";
  const source = () => (props.styled ? "trigger_element" : "trigger");
  const side = () => anchorOf(props.node(), "top_center");
  const trigger = () => <Slot node={props.node} name={source()} ink={props.ink} />;
  return (
    <View {...props.frame.events} testID={props.frame.testID} style={{ flexDirection: "row", flexShrink: 1, minWidth: 0, ...props.frame.style }}>
      <If
        when={props.node().slots[source()] && props.node().slots.content}
        else={
          <If when={props.styled} else={<>{trigger()}</>}>
            <Broken ink={props.ink} message="HoverCard requires trigger_element(element) and content(element)" />
          </If>
        }
      >
        <BaseHoverCard
          openDelay={(p().open_delay as number | undefined) ?? 600}
          closeDelay={(p().close_delay as number | undefined) ?? 300}
          placement={side().placement}
          align={side().align}
          margin={8}
          offset={4}
          popupStyle={props.styled && p().appearance !== false ? surface() : BARE}
          onOpenChange={(e: { open: boolean }) => changed(props.node(), api, e.open)}
          trigger={<View style={{ flexDirection: "row", minWidth: 0 }}>{trigger()}</View>}
        >
          {slot(props, "content")}
        </BaseHoverCard>
      </If>
    </View>
  );
}

// ---- Popup：只有触发处与 `content`，给了内容就显示，开合由脚本决定。

function PopupView(props: DrawProps) {
  let ref: ViewRef | undefined;
  const anchored = signal<ViewRef | null>(null);
  const side = () => anchorOf(props.node(), "top_left");
  return (
    <View {...props.frame.events} testID={props.frame.testID} style={props.frame.style}>
      <View
        ref={(view: ViewRef) => {
          ref = view;
          anchored.set(view);
        }}
      >
        <Slot node={props.node} name="trigger" ink={props.ink} />
      </View>
      <BasePopover
        open={props.node().slots.content !== undefined && anchored() !== null}
        anchor={anchored() ?? ref ?? null}
        placement={side().placement}
        align={side().align}
        margin={8}
        closeOnEscape={false}
        closeOnPressOutside={false}
        popupStyle={BARE}
      >
        <Slot node={props.node} name="content" ink={props.ink} />
      </BasePopover>
    </View>
  );
}

// ---- 注册。

const literal = (owner: string): Method =>
  function (this: Element, value: unknown) {
    if (typeof value !== "string" || !(value in ANCHORS)) throw new TypeError(`${owner}.card_anchor(anchor) expects an anchor literal`);
    this.node.props.anchor = value;
    return this;
  } as Method;

const duration = (name: string): Method =>
  function (this: Element, value: unknown) {
    if (typeof value !== "number" || !Number.isFinite(value) || value < 0 || value > 60_000)
      throw new TypeError(`HoverCard.${name}(milliseconds) expects 0 to 60000`);
    this.node.props[name] = value;
    return this;
  } as Method;

const styledPopover = component("component.Popover", {
  draw: (props) => <PopoverView {...props} styled />,
  methods: {
    ...refuse("Popover"),
    child: noChildren("Popover does not accept children; use content(element)"),
    card_anchor: literal("Popover"),
    default_open: flag("Popover", "default_open"),
    open: flag("Popover", "open"),
    appearance: flag("Popover", "appearance"),
    overlay_closable: flag("Popover", "overlay_closable"),
    on_open_change: on("Popover", "on_open_change"),
  },
});
const styledHoverCard = component("component.HoverCard", {
  draw: (props) => <HoverCardView {...props} styled />,
  methods: {
    ...refuse("HoverCard"),
    child: noChildren("HoverCard does not accept children; use content(element)"),
    trigger_element: function (this: Element, element: unknown) {
      fill(this.node, "trigger_element", element);
      return this;
    } as Method,
    card_anchor: literal("HoverCard"),
    open_delay: duration("open_delay"),
    close_delay: duration("close_delay"),
    appearance: flag("HoverCard", "appearance"),
    on_open_change: on("HoverCard", "on_open_change"),
  },
});
const basePopover = component("base.Popover", { draw: (props) => <PopoverView {...props} styled={false} /> });
const baseHoverCard = component("base.HoverCard", { draw: (props) => <HoverCardView {...props} styled={false} /> });
const basePopup = component("base.Popup", { draw: PopupView });

provide("gpui-component", {
  Popover: {
    new: (id: unknown, label: unknown) => {
      if (typeof id !== "string" || typeof label !== "string") throw new TypeError("Popover(id, label) expects two strings");
      const element = styledPopover(nonEmpty(id, "Popover id and label must not be empty"));
      element.node.props.label = nonEmpty(label, "Popover id and label must not be empty");
      return element;
    },
  },
  HoverCard: { new: (id: unknown) => styledHoverCard(elementId(id)) },
});
provide("gpui-base", {
  Popover: { new: (id: unknown) => basePopover(elementId(id)) },
  HoverCard: { new: (id: unknown) => baseHoverCard(elementId(id)) },
  Popup: {
    new: (id: unknown, trigger: unknown) => {
      const element = basePopup(elementId(id));
      fill(element.node, "trigger", trigger);
      return element;
    },
  },
});
