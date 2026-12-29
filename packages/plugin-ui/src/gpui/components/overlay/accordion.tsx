// Accordion / Collapsible：gpui-component（带外观）与 gpui-base（无样式部件）。
import { context, View, type ViewStyle } from "nsh";
import {
  Accordion as BaseAccordion,
  AccordionHeader as BaseHeader,
  AccordionItem as BaseItem,
  AccordionPanel as BasePanel,
  AccordionTrigger as BaseTrigger,
  Collapsible as BaseCollapsible,
} from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import { type Element, fill, type Node } from "../../element";
import { Box, Kids, Slot } from "../../render/draw";
import { call, emit } from "../../render/events";
import { type PointerPress, pointerPress, PressLayer } from "../../render/press";
import { colors } from "../../theme";
import { type ComponentSize } from "../button";
import { component, type DrawProps, elementId, type Method, provide } from "../registry";
import { clickEvent, flag, focusRing, Glyph, on, refuse, sizeMethod, typed } from "./common";

/** 触发器里的指针按下归外层：`onChange` 在手风琴上，按下在触发器上。 */
const TriggerPress = context<PointerPress | null>(null);

const PADDING: Record<ComponentSize, { x: number; y: number; font: number }> = {
  xsmall: { x: 6, y: 4, font: 12 },
  small: { x: 8, y: 6, font: 14 },
  medium: { x: 12, y: 8, font: 14 },
  large: { x: 16, y: 12, font: 16 },
};

function AccordionView(props: DrawProps) {
  const node = () => props.node();
  const open = () => node().kids.flatMap((item, i) => (item.props.open === true ? [String(i)] : []));
  const bordered = (): ViewStyle =>
    node().props.bordered === false ? {} : { borderWidth: 1, borderColor: colors().border, borderRadius: uiTheme().radius.lg, overflow: "hidden" };
  const press = pointerPress(node);
  return (
    <BaseAccordion
      testID={props.frame.testID}
      value={open()}
      multiple={node().props.multiple === true}
      onChange={({ value }) =>
        press.activate(() => {
          const handler = node().on.on_toggle;
          if (handler) call(node(), "Accordion.on_toggle", handler, value.map(Number).sort((a, b) => a - b));
        })
      }
      style={{ flexDirection: "column", width: "100%", minWidth: 0, ...bordered(), ...props.frame.style }}
    >
      <TriggerPress.Provider value={press}>
        <Kids of={() => node().kids} ink={props.ink} />
      </TriggerPress.Provider>
    </BaseAccordion>
  );
}

function AccordionItemView(props: DrawProps) {
  const node = () => props.node();
  const group = () => node().parent;
  const index = () => group()?.kids.indexOf(node()) ?? 0;
  const size = () => PADDING[(group()?.props.size as ComponentSize | undefined) ?? "medium"];
  const disabled = () => node().props.disabled === true;
  const last = () => index() === (group()?.kids.length ?? 1) - 1;
  const ink = () => ({ ...props.ink(), fontSize: size().font, lineHeight: undefined, lineHeightRatio: 1.618 });
  const press = TriggerPress();
  // 只有作为 Accordion 子节点时才画（源码里部件脱离父组件什么也不画）。
  return (
    <If when={group()?.kind === "component.Accordion"}>
      <BaseItem
        value={String(index())}
        disabled={disabled()}
        style={{ flexDirection: "column", minWidth: 0, ...(last() ? null : { borderBottomWidth: 1, borderColor: colors().border }), ...props.frame.style }}
      >
        <BaseHeader level={3}>
          <BaseTrigger
            style={{
              flexDirection: "row",
              alignItems: "center",
              justifyContent: "space-between",
              columnGap: 12,
              paddingLeft: size().x,
              paddingRight: size().x,
              paddingTop: size().y,
              paddingBottom: size().y,
              opacity: disabled() ? 0.5 : 1,
            }}
            hoverStyle={disabled() ? undefined : { backgroundColor: colors().muted }}
            focusVisibleStyle={focusRing()}
          >
            <View style={{ flexDirection: "row", alignItems: "center", flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
              <Slot node={props.node} name="title" ink={() => ({ ...ink(), fontWeight: 500 })} />
            </View>
            <If when={!disabled()}>
              <Glyph name={node().props.open === true ? "chevron-up" : "chevron-down"} color={colors().muted_foreground} size={14} />
            </If>
            <PressLayer node={props.node} press={press ?? undefined} />
          </BaseTrigger>
        </BaseHeader>
        <BasePanel reveal>
          <View style={{ flexDirection: "column", minWidth: 0, paddingLeft: size().x, paddingRight: size().x, paddingBottom: size().y }}>
            <Kids of={() => node().kids} ink={ink} />
          </View>
        </BasePanel>
      </BaseItem>
    </If>
  );
}

function CollapsibleView(props: DrawProps) {
  const node = () => props.node();
  return (
    <View {...props.frame.events} testID={props.frame.testID} style={{ flexDirection: "column", minWidth: 0, ...props.frame.style }}>
      {/* gpui-shell 先放 `content` 再追加子节点，绘制顺序照此。 */}
      <BaseCollapsible open={node().props.open === true} reveal content={<Slot node={props.node} name="content" ink={props.ink} />} />
      <Kids of={() => node().kids} ink={props.ink} />
    </View>
  );
}

const title: Method = function (this: Element, element: unknown) {
  fill(this.node, "title", element);
  return this;
} as Method;

const accordion = component("component.Accordion", {
  draw: AccordionView,
  methods: {
    ...refuse("Accordion"),
    multiple: flag("Accordion", "multiple"),
    bordered: flag("Accordion", "bordered"),
    size: sizeMethod,
    on_toggle: on("Accordion", "on_toggle"),
    child: typed("Accordion", "AccordionItem"),
  },
});
const accordionItem = component("component.AccordionItem", {
  draw: AccordionItemView,
  methods: { ...refuse("AccordionItem", "disabled"), title, open: flag("AccordionItem", "open"), disabled: flag("AccordionItem", "disabled") },
});
const collapsible = component("component.Collapsible", {
  draw: CollapsibleView,
  methods: {
    ...refuse("Collapsible"),
    open: flag("Collapsible", "open"),
    motion_id: function (this: Element, id: unknown) {
      if (typeof id !== "string") throw new TypeError("Collapsible.motion_id(id) expects a string");
      this.node.props.motion_id = id;
      return this;
    } as Method,
  },
});

provide("gpui-component", {
  Accordion: { new: (id: unknown) => accordion(elementId(id)) },
  AccordionItem: { new: () => accordionItem() },
  Collapsible: { new: () => collapsible() },
});

// ---- gpui-base：每个部件单独绘制；一项自带一个单项手风琴提供语义与键盘。

const triggerOf = (item: Node): Node | undefined => item.slots.header?.[0]?.slots.trigger?.[0];

function BaseItemView(props: DrawProps) {
  const node = () => props.node();
  const press = pointerPress(() => triggerOf(node()) ?? node());
  return (
    <BaseAccordion
      value={node().props.open === true ? ["item"] : []}
      multiple
      onChange={({ value }) => {
        const trigger = triggerOf(node());
        if (!trigger) return;
        press.activate(() => {
          emit(trigger, "on_click", clickEvent());
          const handler = trigger.on.on_change;
          if (handler) call(trigger, "AccordionTrigger.on_change", handler, value.includes("item"));
        });
      }}
      style={{ flexDirection: "column", alignSelf: "stretch", minWidth: 0 }}
    >
      <BaseItem value="item" disabled={node().props.disabled === true} style={{ flexDirection: "column", ...props.frame.style }}>
        <TriggerPress.Provider value={press}>
          <Slot node={props.node} name="header" ink={props.ink} />
          <Slot node={props.node} name="panel" ink={props.ink} />
          <Kids of={() => node().kids} ink={props.ink} />
        </TriggerPress.Provider>
      </BaseItem>
    </BaseAccordion>
  );
}

function BaseHeaderView(props: DrawProps) {
  return (
    <If when={props.node().parent?.kind === "base.AccordionItem"}>
      <BaseHeader level={(props.node().props.aria_level as number | undefined) ?? 3} style={{ flexDirection: "column", ...props.frame.style }}>
        <Slot node={props.node} name="trigger" ink={props.ink} />
        <Kids of={() => props.node().kids} ink={props.ink} />
      </BaseHeader>
    </If>
  );
}

function BaseTriggerView(props: DrawProps) {
  const press = TriggerPress();
  return (
    <If when={props.node().parent?.kind === "base.AccordionHeader"}>
      <BaseTrigger
        testID={props.frame.testID}
        style={props.frame.style}
        hoverStyle={props.frame.hoverStyle}
        activeStyle={props.frame.activeStyle}
        focusStyle={props.frame.focusStyle}
        accessibilityLabel={props.node().props.accessibility_label as string | undefined}
      >
        <Kids of={() => props.node().kids} ink={props.ink} />
        <PressLayer node={props.node} press={press ?? undefined} />
      </BaseTrigger>
    </If>
  );
}

function BasePanelView(props: DrawProps) {
  return (
    <If when={props.node().parent?.kind === "base.AccordionItem"}>
      <BasePanel keepMounted={props.node().props.keep_mounted === true} style={{ flexDirection: "column", ...props.frame.style }}>
        <Kids of={() => props.node().kids} ink={props.ink} />
      </BasePanel>
    </If>
  );
}

const baseAccordion = component("base.Accordion", { draw: Box });
const baseItem = component("base.AccordionItem", { draw: BaseItemView });
const baseHeader = component("base.AccordionHeader", { draw: BaseHeaderView });
const baseTrigger = component("base.AccordionTrigger", { draw: BaseTriggerView });
const basePanel = component("base.AccordionPanel", { draw: BasePanelView });
const baseCollapsible = component("base.Collapsible", {
  draw: (props) => (
    <View {...props.frame.events} testID={props.frame.testID} style={{ flexDirection: "column", ...props.frame.style }}>
      <Kids of={() => props.node().kids} ink={props.ink} />
      <If when={props.node().props.open === true}>
        <Slot node={props.node} name="content" ink={props.ink} />
      </If>
    </View>
  ),
});

provide("gpui-base", {
  Accordion: { new: (id: unknown) => baseAccordion(elementId(id)) },
  AccordionItem: { new: () => baseItem() },
  AccordionHeader: {
    new: (trigger: unknown) => {
      const header = baseHeader();
      fill(header.node, "trigger", trigger);
      return header;
    },
  },
  AccordionTrigger: { new: (id: unknown) => baseTrigger(elementId(id)) },
  AccordionPanel: { new: () => basePanel() },
  Collapsible: { new: () => baseCollapsible() },
});
