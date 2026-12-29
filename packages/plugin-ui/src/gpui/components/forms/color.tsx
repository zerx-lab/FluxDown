// `ColorPicker`：色块触发器 + 浮层（常用色、色阶与十六进制输入）。脚本拿不到选中值。
import { signal, Text, View, type ViewStyle } from "nsh";
import { Button as BaseButton, Input as BaseInput, Popover as BasePopover } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import { PressLayer } from "../../render/press";
import { textStyle } from "../../render/text";
import { colors } from "../../theme";
import { component, type DrawProps, provide } from "../registry";
import { ColorPickerState } from "./calendar_state";
import { focusRing, prop, refuse, stateOf, string, textProp, word } from "./common";

// 调色板是用户挑选的数据色，不属于界面主题。
const PALETTE = [
  ["#ef4444", "#f87171", "#f97316", "#fb923c", "#eab308", "#facc15", "#22c55e", "#4ade80", "#06b6d4", "#22d3ee", "#3b82f6", "#60a5fa"],
  ["#d6d3d1", "#fecaca", "#fed7aa", "#fef08a", "#bbf7d0", "#a5f3fc", "#bfdbfe", "#e9d5ff", "#fbcfe8"],
  ["#a8a29e", "#f87171", "#fb923c", "#facc15", "#4ade80", "#22d3ee", "#60a5fa", "#c084fc", "#f472b6"],
  ["#78716c", "#ef4444", "#f97316", "#eab308", "#22c55e", "#06b6d4", "#3b82f6", "#a855f7", "#ec4899"],
  ["#57534e", "#dc2626", "#ea580c", "#ca8a04", "#16a34a", "#0891b2", "#2563eb", "#9333ea", "#db2777"],
  ["#292524", "#991b1b", "#9a3412", "#854d0e", "#166534", "#155e75", "#1e40af", "#6b21a8", "#9d174d"],
];

/** gpui-base 的 `parse_hex`：`#` 可省，3 / 4 / 6 / 8 位十六进制。 */
function parseHex(value: string): string | undefined {
  const hex = value.replace(/^#/, "");
  if (/^([0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/i.test(hex)) return `#${hex.toLowerCase()}`;
}

function Swatch(props: { color: string; selected: boolean; onPick: () => void }) {
  return (
    <BaseButton
      accessibilityLabel={props.color}
      accessibilityState={{ selected: props.selected }}
      onPress={props.onPick}
      style={{
        width: 20,
        height: 20,
        flexShrink: 0,
        borderRadius: 4,
        borderWidth: props.selected ? 2 : 1,
        borderColor: props.selected ? colors().foreground : withAlpha(colors().foreground, 0.15),
        backgroundColor: props.color,
      }}
      focusVisibleStyle={focusRing()}
    />
  );
}

function ColorPickerView(props: DrawProps) {
  const state = () => props.node().props.state as ColorPickerState;
  const open = signal(false);
  const draft = signal("");
  const label = () => textProp(props.node(), "label");
  const pick = (color: string) => {
    state().picked.set(color);
    open.set(false);
  };
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{ flexDirection: "row", alignItems: "center", flexShrink: 1, ...props.frame.style }}
    >
      <BasePopover
        open={open()}
        onOpenChange={(e: { open: boolean }) => {
          draft.set(state().picked() ?? "");
          open.set(e.open);
        }}
        placement="bottom"
        align="start"
        offset={4}
        popupStyle={{
          width: 280,
          padding: 12,
          rowGap: 8,
          borderWidth: 1,
          borderColor: colors().border,
          borderRadius: uiTheme().radius.lg,
          backgroundColor: colors().background,
          boxShadow: "0 8px 24px #00000033",
        }}
        trigger={
          // 标签与色块同属触发器（点标签也开合）；原生浮层触发器按下时 `stop_propagation`。
          <View
            accessibilityLabel={textProp(props.node(), "accessibility_label") ?? label() ?? word("pickColor")}
            role="button"
            style={{ flexDirection: "row", alignItems: "center", columnGap: 8, flexShrink: 1 }}
          >
            <View
              style={{
                width: 32,
                height: 32,
                flexShrink: 0,
                borderRadius: uiTheme().radius.md,
                borderWidth: 1,
                borderColor: colors().input,
                backgroundColor: state().picked() ?? "#00000000",
              }}
            />
            <If when={label() !== undefined}>
              <Text style={textStyle({ color: colors().foreground, ...props.ink(), flexShrink: 1 }) as ViewStyle}>{label()}</Text>
            </If>
            <PressLayer node={props.node} swallow />
          </View>
        }
      >
        <Each of={PALETTE} key={(_: string[], i: number) => i}>
          {(row: () => string[]) => (
            <View style={{ flexDirection: "row", flexWrap: "wrap", columnGap: 2.5, rowGap: 4 }}>
              <Each of={row()} key={(color: string) => color}>
                {(color: () => string) => <Swatch color={color()} selected={state().picked() === color()} onPick={() => pick(color())} />}
              </Each>
            </View>
          )}
        </Each>
        <BaseInput
          value={draft()}
          placeholder="#RRGGBB"
          accessibilityLabel={word("hex")}
          autoCapitalize="none"
          autoCorrect={false}
          submitBehavior="submit"
          onChange={({ value }: { value: string }) => draft.set(value)}
          // 键入的值回车才提交并关闭；Esc 与点外面丢弃。
          onSubmit={() => {
            const color = parseHex(draft());
            if (color) pick(color);
          }}
          style={{
            height: 28,
            paddingLeft: 8,
            paddingRight: 8,
            borderWidth: 1,
            borderColor: colors().input,
            borderRadius: uiTheme().radius.md,
            fontSize: 13,
            color: colors().foreground,
            placeholderColor: colors().muted_foreground,
            caretColor: colors().primary,
          }}
        />
      </BasePopover>
    </View>
  );
}

const picker = component("component.ColorPicker", {
  draw: ColorPickerView,
  methods: {
    label: prop("label", "ColorPicker.label", string),
    accessibility_label: prop("accessibility_label", "ColorPicker.accessibility_label", string),
    ...refuse("disabled", "selected", "on_click"),
  },
});

provide("gpui-component", {
  ColorPickerState: { new: () => new ColorPickerState() },
  ColorPicker: {
    new: (state: unknown) => {
      const element = picker();
      element.node.props.state = stateOf(state, ColorPickerState, "ColorPicker.new(state)");
      return element;
    },
  },
});
