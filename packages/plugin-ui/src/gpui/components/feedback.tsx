// `Spinner` / `Separator` 系列 / `Skeleton`。
import { Text, View, type ViewStyle } from "nsh";
import type { Element } from "../element";
import { remSize } from "../style";
import { colors } from "../theme";
import { textStyle } from "../render/text";
import { componentSize, LoaderIcon, type SpinEase } from "./button";
import { parseColor } from "./display/palette";
import { component, type DrawProps, type Method, provide, record } from "./registry";

const SPINNER_SIZE = { xsmall: 12, small: 14, medium: 16, large: 24 } as const;

function SpinnerView(props: DrawProps) {
  const size = () => SPINNER_SIZE[(props.node().props.size as keyof typeof SPINNER_SIZE | undefined) ?? "medium"];
  const color = () => (props.node().props.color as string | undefined) ?? (props.ink().color as string);
  return (
    <View testID={props.frame.testID} role="progressbar" style={{ flexShrink: 0, ...props.frame.style }}>
      <LoaderIcon size={size()} color={color()} icon={props.node().props.icon as string | undefined} ease={props.node().props.ease as SpinEase | undefined} />
    </View>
  );
}

function SeparatorView(props: DrawProps & { vertical: boolean; dashed: boolean }) {
  const color = () => (props.node().props.color as string | undefined) ?? colors().border;
  const dashed = () => props.dashed || props.node().props.dashed === true;
  const label = () => props.node().props.label as string | undefined;
  const line = (): ViewStyle => ({
    flexGrow: 1,
    flexShrink: 1,
    ...(props.vertical ? { width: 1, borderLeftWidth: 1 } : { height: 1, borderTopWidth: 1 }),
    borderColor: color(),
    borderStyle: dashed() ? "dashed" : "solid",
  });
  return (
    <View
      testID={props.frame.testID}
      style={{
        flexDirection: props.vertical ? "column" : "row",
        alignItems: "center",
        alignSelf: "stretch",
        flexShrink: 0,
        columnGap: 8,
        rowGap: 8,
        ...props.frame.style,
      }}
    >
      <View style={line()} />
      <If when={label() !== undefined}>
        <Text style={textStyle({ ...props.ink(), color: colors().muted_foreground, fontSize: 12, lineHeight: 16 }) as ViewStyle}>{label()}</Text>
        <View style={line()} />
      </If>
    </View>
  );
}

function SkeletonView(props: DrawProps) {
  return (
    <View
      testID={props.frame.testID}
      accessibilityElementsHidden
      style={{
        animationName: "pulse",
        animationDuration: 2000,
        animationIterationCount: "infinite",
        width: "100%",
        height: remSize(),
        flexShrink: 1,
        minWidth: 0,
        backgroundColor: colors().muted,
        opacity: props.node().props.secondary === true ? 0.5 : 1,
        ...props.frame.style,
      }}
    />
  );
}

const spinner = component("component.Spinner", {
  draw: SpinnerView,
  methods: {
    size: function (this: Element, value: unknown) {
      this.node.props.size = componentSize(value);
      return this;
    },
    color: function (this: Element, value: unknown) {
      this.node.props.color = parseColor(value, "Spinner.color");
      return this;
    },
    icon: function (this: Element, value: unknown) {
      if (value !== "loader" && value !== "loader_circle") throw new TypeError("Spinner.icon(icon) expects an icon literal");
      this.node.props.icon = value.replace("_", "-");
      return this;
    },
    ease: function (this: Element, value: unknown) {
      if (value !== "linear" && value !== "ease_in_out" && value !== "ease_out_quint")
        throw new TypeError("Spinner.ease(ease) expects an easing literal");
      this.node.props.ease = value;
      return this;
    },
  },
});

const separatorMethods: Record<string, Method> = { label: record("label", ""), color: record("color", ""), dashed: record("dashed") };
const separator = (kind: string, vertical: boolean, dashed: boolean) =>
  component(kind, { draw: (props) => <SeparatorView {...props} vertical={vertical} dashed={dashed} />, methods: separatorMethods });

const horizontal = separator("component.Separator", false, false);
const vertical = separator("component.VerticalSeparator", true, false);
const dashed = separator("component.DashedSeparator", false, true);
const verticalDashed = separator("component.VerticalDashedSeparator", true, true);
const skeleton = component("component.Skeleton", { draw: SkeletonView, methods: { secondary: record("secondary") } });

provide("gpui-component", {
  Spinner: { new: () => spinner() },
  Separator: { new: () => horizontal() },
  VerticalSeparator: { new: () => vertical() },
  DashedSeparator: { new: () => dashed() },
  VerticalDashedSeparator: { new: () => verticalDashed() },
  Skeleton: { new: () => skeleton() },
});
