// `Alert` 系列 / `Breadcrumb` / `Clipboard` / `Progress`（component）。
import { cleanup, signal, Text, View, type ViewStyle } from "nsh";
import { Progress } from "nsh/base";
import { withAlpha } from "../../../ui";
import { writeClipboard } from "../../clipboard";
import { colors } from "../../theme";
import { component, type DrawProps, elementId, provide } from "../registry";
import { bool, filled, finite, noChildren, set, sizeMethod, type Size, str } from "./args";
import { Glyph } from "./glyph";
import { label, radius, semantic } from "./look";

/** 内边距与间距，按尺寸。 */
const ALERT_SPACING: Record<Size, readonly [x: number, y: number, gap: number]> = {
  xsmall: [12, 6, 6],
  small: [12, 8, 6],
  medium: [16, 10, 12],
  large: [20, 14, 12],
};
type Tone = "default" | "info" | "success" | "warning" | "error";
const ALERT_ICONS: Record<Tone, string> = {
  default: "info",
  info: "info",
  success: "circle-check",
  warning: "triangle-alert",
  error: "circle-x",
};

function alertColors(tone: Tone) {
  if (tone === "default") return { fg: colors().foreground, bg: colors().background, border: colors().border };
  const color = tone === "error" ? colors().destructive : semantic(tone);
  return { fg: color, bg: withAlpha(color, 0.04), border: withAlpha(color, 0.3) };
}

function AlertView(props: DrawProps & { tone: Tone }) {
  const p = () => props.node().props;
  const banner = () => p().banner === true;
  const metrics = () => ALERT_SPACING[(p().size as Size | undefined) ?? "medium"];
  const look = () => alertColors(props.tone);
  const title = () => (banner() ? undefined : (p().title as string | undefined));
  const text = () => label({ ...props.ink(), color: look().fg, fontSize: 14 });
  return (
    <If when={p().visible !== false}>
      <View
        {...props.frame.events}
        testID={props.frame.testID}
        tooltip={props.frame.tooltip}
        role="alert"
        style={{
          width: "100%",
          flexDirection: "row",
          alignItems: banner() ? "center" : "flex-start",
          columnGap: metrics()[2],
          paddingLeft: metrics()[0],
          paddingRight: metrics()[0],
          paddingTop: metrics()[1],
          paddingBottom: metrics()[1],
          borderRadius: banner() ? 0 : radius().md,
          borderWidth: 1,
          borderColor: look().border,
          backgroundColor: look().bg,
          ...props.frame.style,
        }}
      >
        <View style={{ marginTop: banner() ? 0 : 5 }}>
          <Glyph name={ALERT_ICONS[props.tone]} color={look().fg} />
        </View>
        <View style={{ flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
          <If when={title() !== undefined}>
            <Text style={{ ...text(), fontWeight: "600", numberOfLines: 1 } as ViewStyle}>{title()}</Text>
          </If>
          <Text style={text()}>{p().message as string}</Text>
        </View>
      </View>
    </If>
  );
}

function BreadcrumbView(props: DrawProps) {
  const labels = () => props.node().props.labels as readonly string[];
  const text = (current: boolean) => label({ ...props.ink(), color: current ? colors().foreground : colors().muted_foreground, fontSize: 14 });
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      role="navigation"
      accessibilityLabel="Breadcrumb"
      style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", columnGap: 6, rowGap: 4, minWidth: 0, ...props.frame.style }}
    >
      <Each of={labels()}>
        {(item, index) => (
          <View style={{ flexDirection: "row", alignItems: "center", columnGap: 6, flexShrink: 1, minWidth: 0 }}>
            <If when={index() > 0}>
              <Glyph name="chevron-right" size={14} color={colors().muted_foreground} />
            </If>
            <Text style={{ ...text(index() === labels().length - 1), numberOfLines: 1, flexShrink: 1 } as ViewStyle}>{item()}</Text>
          </View>
        )}
      </Each>
    </View>
  );
}

function ClipboardView(props: DrawProps) {
  const p = () => props.node().props;
  const copied = signal(false);
  let timer: number | undefined;
  cleanup(() => clearTimeout(timer));
  const copy = () => {
    writeClipboard((p().value as string | undefined) ?? "");
    copied.set(true);
    clearTimeout(timer);
    timer = setTimeout(() => copied.set(false), 2000);
  };
  return (
    <View
      {...props.frame.events}
      role="button"
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      accessibilityLabel={(p().accessibility_label as string | undefined) ?? (copied() ? "Copied" : "Copy")}
      onPress={copy}
      style={{ width: 24, height: 24, flexShrink: 0, alignItems: "center", justifyContent: "center", borderRadius: radius().md, ...props.frame.style }}
      hoverStyle={{ backgroundColor: colors().muted, ...props.frame.hoverStyle }}
      activeStyle={{ opacity: 0.7, ...props.frame.activeStyle }}
      focusVisibleStyle={{ boxShadow: `0 0 0 2px ${colors().ring}` }}
    >
      <Glyph name={copied() ? "check" : "copy"} size={14} color={props.ink().color as string} />
    </View>
  );
}

const BAR_HEIGHT: Record<Size, number> = { xsmall: 4, small: 6, medium: 8, large: 10 };

function ProgressView(props: DrawProps) {
  const p = () => props.node().props;
  const loading = () => p().loading === true;
  const value = () => Math.min(100, Math.max(0, (p().value as number | undefined) ?? 0));
  // 脚本的背景色决定指示条颜色，高度与圆角作用在轨道上。
  const color = () => (props.frame.style.backgroundColor as string | undefined) ?? colors().primary;
  const height = () => (props.frame.style.height as number | undefined) ?? BAR_HEIGHT[(p().size as Size | undefined) ?? "medium"];
  const round = () => (props.frame.style.borderRadius as number | undefined) ?? 9999;
  const outer = () => {
    const { backgroundColor, height, borderRadius, ...rest } = props.frame.style;
    return rest;
  };
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      // 与原生一样不自带宽度：纵列里随父级拉伸，居中的横排里收为零。
      style={{ minWidth: 0, ...outer() }}
    >
      <Progress
        value={value()}
        indeterminate={loading()}
        accessibilityLabel={(p().accessibility_label as string | undefined) ?? "Progress"}
        style={{ alignSelf: "stretch" }}
        trackStyle={{ height: height(), overflow: "hidden", borderRadius: round(), backgroundColor: withAlpha(color(), 0.2) }}
        indicatorClass={loading() ? "w-2/5 animate-pulse motion-reduce:animate-none" : ""}
        indicatorStyle={{ height: height(), borderRadius: round(), backgroundColor: color() }}
      />
    </View>
  );
}

const alert = (kind: string, tone: Tone) =>
  component(kind, {
    draw: (props) => <AlertView {...props} tone={tone} />,
    methods: {
      title: set("title", (v) => str(v, "Alert.title(title) expects a string")),
      banner: function () {
        this.node.props.banner = true;
        return this;
      },
      visible: set("visible", (v) => bool(v, "Alert.visible(visible) expects a boolean")),
      size: sizeMethod("Alert"),
      child: noChildren("Alert does not accept child elements"),
    },
  });
const alerts = {
  Alert: alert("component.Alert", "default"),
  InfoAlert: alert("component.InfoAlert", "info"),
  SuccessAlert: alert("component.SuccessAlert", "success"),
  WarningAlert: alert("component.WarningAlert", "warning"),
  ErrorAlert: alert("component.ErrorAlert", "error"),
};
const breadcrumb = component("component.Breadcrumb", {
  draw: BreadcrumbView,
  methods: { child: noChildren("Breadcrumb does not accept child elements") },
});
const clipboard = component("component.Clipboard", {
  draw: ClipboardView,
  methods: {
    value: set("value", (v) => str(v, "Clipboard.value(value) expects a string")),
    tooltip: set("tooltip", (v) => str(v, "Clipboard.tooltip(tooltip) expects a string")),
    accessibility_label: set("accessibility_label", (v) => str(v, "Clipboard.accessibility_label expects a string")),
    child: noChildren("Clipboard does not accept child elements"),
  },
});
const progress = component("component.Progress", {
  draw: ProgressView,
  methods: {
    value: set("value", (v) => finite(v, "Progress.value(value) expects a finite number")),
    loading: set("loading", (v) => bool(v, "Progress.loading(loading) expects a boolean")),
    accessibility_label: set("accessibility_label", (v) => str(v, "Progress.accessibility_label expects a string")),
    size: sizeMethod("Progress"),
    child: noChildren("Progress does not accept children"),
  },
});

const alertExports = Object.fromEntries(
  Object.entries(alerts).map(([name, create]) => [
    name,
    {
      new: (id: unknown, message: unknown) => {
        const usage = `${name}(id, message) expects two strings`;
        const key = str(id, usage);
        const element = create(key);
        element.node.props.message = str(message, usage);
        if (!key) throw new TypeError("Alert id must not be empty");
        return element;
      },
    },
  ]),
);

provide("gpui-component", {
  ...alertExports,
  Breadcrumb: {
    new: (labels: unknown) => {
      if (!Array.isArray(labels) || !labels.every((item) => typeof item === "string"))
        throw new TypeError("Breadcrumb(labels) expects an array of strings");
      const element = breadcrumb();
      element.node.props.labels = [...labels];
      return element;
    },
  },
  Clipboard: { new: (id: unknown) => clipboard(elementId(id)) },
  Progress: { new: (id: unknown) => progress(filled(id, "Progress expects a non-empty string id")) },
});
