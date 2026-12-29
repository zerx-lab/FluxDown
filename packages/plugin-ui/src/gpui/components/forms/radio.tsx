// `Radio` / `RadioGroup` / `HorizontalRadioGroup`。组内选中项与回调归组，单独使用时归自己。
import { context, Text, View, type ViewStyle } from "nsh";
import { Radio as BaseRadio, RadioGroup as BaseRadioGroup } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import type { Element } from "../../element";
import { Kids } from "../../render/draw";
import { pointerPress, PressLayer } from "../../render/press";
import { textStyle } from "../../render/text";
import { colors } from "../../theme";
import { Glyph } from "./glyph";
import { component, type DrawProps, elementId, listen, type Method, provide, record } from "../registry";
import { accessibleName, boolean, change, flag, focusRing, integer, onlyChildren, prop, refuse, sizeMethod, sizeOf, textProp } from "./common";

interface Group {
  selected(): number | undefined;
  disabled(): boolean;
  select(index: number): void;
}
const Grouped = context<Group | null>(null);

// 同 gpui-component：选中是实底圆里打勾。
const MARK = {
  xsmall: { box: 12, mark: 8, font: 12 },
  small: { box: 14, mark: 10, font: 14 },
  medium: { box: 16, mark: 12, font: 14 },
  large: { box: 18, mark: 14, font: 16 },
} as const;

function RadioView(props: DrawProps) {
  const group = Grouped();
  const index = () => props.node().parent?.kids.indexOf(props.node()) ?? 0;
  const checked = () => (group ? group.selected() === index() : flag(props.node(), "checked"));
  const disabled = () => group?.disabled() ?? false;
  const size = () => MARK[sizeOf(props.node())];
  const faded = (color: string) => (disabled() ? withAlpha(color, 0.5) : color);
  const press = pointerPress(props.node, () => checked() && !disabled());
  return (
    <BaseRadio
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      checked={checked()}
      disabled={disabled()}
      accessibilityLabel={accessibleName(props.node())}
      focusable={props.node().props.tab_stop === false ? false : undefined}
      onChange={() =>
        press.activate(() => {
          // 单选项不能取消自己：已选中的不再回调。
          if (checked()) return;
          if (group) group.select(index());
          else change(props.node(), true);
        })
      }
      style={{
        flexDirection: "row",
        alignItems: "center",
        columnGap: 8,
        flexShrink: 1,
        minWidth: 0,
        ...props.frame.style,
      }}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
      focusVisibleStyle={{ borderRadius: uiTheme().radius.sm, ...focusRing() }}
    >
      <View
        style={{
          width: size().box,
          height: size().box,
          flexShrink: 0,
          alignItems: "center",
          justifyContent: "center",
          borderRadius: 9999,
          borderWidth: 1,
          borderColor: faded(checked() ? colors().primary : colors().muted_foreground),
          backgroundColor: checked() ? faded(colors().primary) : colors().background,
        }}
      >
        <If when={checked()}>
          <Glyph name="check" size={size().mark} color={faded(colors().primary_foreground)} />
        </If>
      </View>
      <If when={textProp(props.node(), "label") !== undefined}>
        <Text
          style={
            textStyle({
              ...props.ink(),
              ...(disabled() ? { color: colors().muted_foreground } : null),
              fontSize: size().font,
              lineHeight: Math.round(size().font * 1.25),
              flexShrink: 1,
            }) as ViewStyle
          }
        >
          {textProp(props.node(), "label")}
        </Text>
      </If>
      <Kids of={() => props.node().kids} ink={props.ink} />
      {/* 原生按下时 `prevent_default`，禁用时同样。 */}
      <PressLayer node={props.node} keepFocus press={press} />
    </BaseRadio>
  );
}

function GroupView(props: DrawProps & { horizontal: boolean }) {
  const group: Group = {
    selected: () => props.node().props.selected_index as number | undefined,
    disabled: () => flag(props.node(), "disabled"),
    select: (index) => change(props.node(), index),
  };
  return (
    <BaseRadioGroup
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      axis={props.horizontal ? "horizontal" : "vertical"}
      style={{
        flexDirection: props.horizontal ? "row" : "column",
        flexWrap: props.horizontal ? "wrap" : "nowrap",
        alignItems: props.horizontal ? "center" : "flex-start",
        columnGap: 12,
        rowGap: 12,
        // gpui-component 的单选组默认 `flex_1`。
        flexGrow: 1,
        flexShrink: 1,
        minWidth: 0,
        ...props.frame.style,
      }}
    >
      <Grouped.Provider value={group}>
        <Kids of={() => props.node().kids} ink={props.ink} />
      </Grouped.Provider>
    </BaseRadioGroup>
  );
}

const radio = component("component.Radio", {
  draw: RadioView,
  methods: {
    label: record("label", ""),
    tab_stop: prop("tab_stop", "Radio.tab_stop", boolean),
    size: sizeMethod,
    on_change: listen("on_change"),
    ...refuse("disabled", "selected", "on_click"),
  },
});

const groupMethods: Record<string, Method> = {
  selected_index: prop("selected_index", "RadioGroup.selected_index(index)", (value, api) => integer(value, api, 0)),
  disabled: prop("disabled", "RadioGroup.disabled", boolean),
  on_change: listen("on_change"),
  ...onlyChildren("RadioGroup", "component.Radio"),
  ...refuse("selected", "on_click"),
};
const vertical = component("component.RadioGroup", { draw: (props) => <GroupView {...props} horizontal={false} />, methods: groupMethods });
const horizontal = component("component.HorizontalRadioGroup", { draw: (props) => <GroupView {...props} horizontal />, methods: groupMethods });

provide("gpui-component", {
  Radio: { new: (id: unknown) => radio(elementId(id)) },
  RadioGroup: { new: (id: unknown) => vertical(elementId(id)) },
  HorizontalRadioGroup: { new: (id: unknown) => horizontal(elementId(id)) },
});

function HeadlessRadio(props: DrawProps) {
  const checked = () => flag(props.node(), "checked");
  const press = pointerPress(props.node, () => checked() && !flag(props.node(), "disabled"));
  return (
    <BaseRadio
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      checked={checked()}
      disabled={flag(props.node(), "disabled")}
      accessibilityLabel={accessibleName(props.node())}
      focusable={props.node().props.tab_stop === false ? false : undefined}
      onChange={() =>
        press.activate(() => {
          if (!checked()) change(props.node(), true);
        })
      }
      style={{ flexShrink: 1, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
      focusStyle={props.frame.focusStyle}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
      <PressLayer node={props.node} press={press} />
    </BaseRadio>
  );
}

function HeadlessRadioGroup(props: DrawProps) {
  return (
    <BaseRadioGroup
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      axis={(props.node().props.axis as "horizontal" | "vertical" | undefined) ?? "vertical"}
      accessibilityLabel={props.node().props.accessibility_label as string | undefined}
      style={{ flexShrink: 1, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </BaseRadioGroup>
  );
}

const baseRadio = component("base.Radio", {
  draw: HeadlessRadio,
  methods: {
    set_position: function (this: Element, position: unknown, size: unknown) {
      this.node.props.set_position = [integer(position, "set_position(position, size)"), integer(size, "set_position(position, size)")];
      return this;
    } as Method,
  },
});
const baseGroup = component("base.RadioGroup", { draw: HeadlessRadioGroup });

provide("gpui-base", {
  Radio: { new: (id: unknown) => baseRadio(elementId(id)) },
  RadioGroup: { new: (id: unknown) => baseGroup(elementId(id)) },
});
