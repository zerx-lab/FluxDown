// Stepper / StepperItem。
import { View, type ViewStyle } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import { Kids } from "../../render/draw";
import { call } from "../../render/events";
import { pointerPress, PressLayer } from "../../render/press";
import { splitStyle } from "../../render/text";
import { colors } from "../../theme";
import type { ComponentSize } from "../button";
import { component, type DrawProps, elementId, provide } from "../registry";
import { type Entry, flag, focusRing, index, indexed, Label, on, refuse, sizeMethod, typed } from "./common";

// 圆点尺寸与字号同源码：字号取比组件尺寸小一档。
const DOT: Record<ComponentSize, { dot: number; font: number }> = {
  xsmall: { dot: 8, font: 12 },
  small: { dot: 18, font: 12 },
  medium: { dot: 24, font: 14 },
  large: { dot: 32, font: 16 },
};

function StepperView(props: DrawProps) {
  const node = () => props.node();
  const vertical = () => node().props.vertical === true;
  const centered = () => node().props.text_center === true && !vertical();
  const size = () => DOT[(node().props.size as ComponentSize | undefined) ?? "medium"];
  const current = () => (node().props.selected_index as number | undefined) ?? 0;
  // 步骤点击原生不截断，祖先的 `on_click` 照常；禁用时 NSH 把点按直接交给祖先。
  const press = pointerPress(node);
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      role="list"
      style={{ flexDirection: vertical() ? "column" : "row", width: "100%", alignItems: vertical() ? "stretch" : "flex-start", minWidth: 0, ...props.frame.style }}
    >
      <Each of={indexed(node().kids)} key={(e: Entry) => e.i}>
        {(entry) => {
          const item = () => entry().node;
          const i = () => entry().i;
          const last = () => i() === node().kids.length - 1;
          const off = () => node().props.disabled === true || item().props.disabled === true;
          const reached = () => i() <= current();
          const line = (): ViewStyle => ({ position: "absolute", backgroundColor: i() < current() ? colors().primary : colors().border });
          // 横向除末项外等分剩余宽度；居中排版时末项也参与，分隔线从本项中心连到下一项中心。
          const grows = () => !vertical() && (centered() || !last());
          return (
            <View
              style={{
                position: "relative",
                flexDirection: vertical() ? "column" : "row",
                alignItems: "flex-start",
                justifyContent: centered() ? "center" : "flex-start",
                flexGrow: grows() ? 1 : 0,
                flexBasis: grows() ? 0 : undefined,
                flexShrink: vertical() ? 0 : 1,
                minWidth: 0,
                ...(splitStyle(item().style).box as ViewStyle),
              }}
            >
              <BaseButton
                disabled={off()}
                testID={item().key ?? undefined}
                accessibilityState={{ selected: i() === current(), disabled: off() }}
                onPress={() =>
                  press.activate(() => {
                    const handler = node().on.on_change;
                    if (handler) call(node(), "Stepper.on_change", handler, i());
                  })
                }
                style={{
                  flexDirection: vertical() ? "row" : "column",
                  alignItems: centered() ? "center" : "flex-start",
                  columnGap: 8,
                  rowGap: 4,
                  flexShrink: 1,
                  minWidth: 0,
                  borderRadius: uiTheme().radius.md,
                  opacity: off() ? 0.5 : 1,
                }}
                focusVisibleStyle={focusRing()}
              >
                <View
                  style={{
                    width: size().dot,
                    height: size().dot,
                    borderRadius: 9999,
                    flexShrink: 0,
                    alignItems: "center",
                    justifyContent: "center",
                    backgroundColor: reached() ? colors().primary : colors().secondary,
                  }}
                >
                  <If when={size().dot > 8}>
                    <Label
                      ink={props.ink}
                      text={String(i() + 1)}
                      style={{ color: reached() ? colors().primary_foreground : colors().secondary_foreground, fontSize: size().font, lineHeight: size().font + 4, lineHeightRatio: undefined }}
                    />
                  </If>
                </View>
                <View style={{ flexDirection: "column", flexShrink: 1, minWidth: 0, alignItems: centered() ? "center" : "flex-start" }}>
                  <Kids of={() => item().kids} ink={() => ({ ...props.ink(), fontSize: size().font, lineHeight: undefined, lineHeightRatio: 1.618, textAlign: centered() ? "center" : undefined })} />
                </View>
                <PressLayer node={node} press={press} />
              </BaseButton>
              <If when={!last()}>
                <View
                  accessibilityElementsHidden
                  style={
                    vertical()
                      ? { width: 2, left: 0, top: 0, bottom: 0, marginLeft: size().dot / 2, marginTop: size().dot + 4, marginBottom: 4, ...line() }
                      : {
                          height: 2,
                          top: 0,
                          marginTop: size().dot / 2,
                          ...(centered()
                            ? { left: "50%", right: "-50%", marginLeft: size().dot / 2 + 4, marginRight: size().dot / 2 + 4 }
                            : { left: 0, right: 0, marginLeft: size().dot + 4, marginRight: 4 }),
                          ...line(),
                        }
                  }
                />
              </If>
            </View>
          );
        }}
      </Each>
    </View>
  );
}

const stepperItem = component("component.StepperItem", {
  draw: () => <></>,
  methods: { ...refuse("StepperItem", "disabled"), disabled: flag("StepperItem", "disabled") },
});
const stepper = component("component.Stepper", {
  draw: StepperView,
  methods: {
    ...refuse("Stepper", "disabled"),
    selected_index: index("Stepper", "selected_index"),
    vertical: flag("Stepper", "vertical"),
    text_center: flag("Stepper", "text_center"),
    disabled: flag("Stepper", "disabled"),
    size: sizeMethod,
    on_change: on("Stepper", "on_change"),
    child: typed("Stepper", "StepperItem"),
  },
});

provide("gpui-component", {
  StepperItem: { new: () => stepperItem() },
  Stepper: { new: (id: unknown) => stepper(elementId(id)) },
});
