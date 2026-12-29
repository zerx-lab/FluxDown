// 对话部件：`Attachment` / `Bubble` / `Marker` / `Message` / `ShimmerText`。
import { cleanup, computed, effect, signal, Text, View, type ViewStyle } from "nsh";
import { withAlpha } from "../../../ui";
import type { Element } from "../../element";
import { Kids } from "../../render/draw";
import { colors } from "../../theme";
import { LoaderIcon } from "../button";
import { component, type DrawProps, provide } from "../registry";
import { bool, filled, finite, noChildren, oneOf, set, sizeMethod, type Size, str } from "./args";
import { inked, label, radius } from "./look";

const STATUSES = ["pending", "uploading", "processing", "failed", "complete"] as const;
const AXES = ["horizontal", "vertical"] as const;
const ALIGNMENTS = ["start", "end"] as const;
const BUBBLES = ["filled", "secondary", "muted", "tinted", "outline", "ghost", "destructive"] as const;
const MARKERS = ["plain", "separator", "border"] as const;
const LOADING_STYLES = ["spinner", "shimmer"] as const;

const CARD: Record<Size, { height: number; width: number; padding: number; inset: number; gap: number; font: number }> = {
  xsmall: { height: 40, width: 176, padding: 6, inset: 4, gap: 6, font: 11 },
  small: { height: 48, width: 200, padding: 8, inset: 6, gap: 8, font: 12 },
  medium: { height: 56, width: 232, padding: 12, inset: 8, gap: 10, font: 13 },
  large: { height: 64, width: 272, padding: 16, inset: 12, gap: 12, font: 14 },
};

function AttachmentView(props: DrawProps) {
  const p = () => props.node().props;
  const metrics = () => CARD[(p().size as Size | undefined) ?? "medium"];
  const status = () => (p().status as (typeof STATUSES)[number] | undefined) ?? "complete";
  const vertical = () => p().axis === "vertical";
  const ink = inked(props, () => ({ color: colors().foreground, fontSize: metrics().font, lineHeight: undefined, lineHeightRatio: 1.25 }));
  const filledIn = () => props.node().kids.length > 0;
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      accessibilityState={{ busy: status() === "uploading" || status() === "processing" }}
      style={{
        flexDirection: vertical() ? "column" : "row",
        alignItems: vertical() ? "flex-start" : "center",
        flexShrink: 0,
        maxWidth: "100%",
        minWidth: 0,
        columnGap: metrics().gap,
        rowGap: metrics().gap,
        minHeight: metrics().height,
        width: vertical() ? 120 : filledIn() ? metrics().width : undefined,
        paddingTop: metrics().inset,
        paddingBottom: metrics().inset,
        paddingLeft: vertical() ? metrics().inset : metrics().padding,
        paddingRight: vertical() ? metrics().inset : metrics().padding,
        borderRadius: radius().lg,
        borderWidth: 1,
        borderStyle: status() === "pending" ? "dashed" : "solid",
        borderColor: status() === "failed" ? colors().destructive : colors().border,
        backgroundColor: colors().background,
        ...props.frame.style,
      }}
      hoverStyle={props.frame.hoverStyle}
    >
      <View style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, alignSelf: vertical() ? "stretch" : "center", minWidth: 0, rowGap: 2 }}>
        <Kids of={() => props.node().kids} ink={ink} />
      </View>
    </View>
  );
}

function BubbleView(props: DrawProps) {
  const variant = () => (props.node().props.variant as (typeof BUBBLES)[number] | undefined) ?? "filled";
  const look = computed(() => {
    const c = colors();
    switch (variant()) {
      case "secondary":
        return { background: c.muted, color: c.secondary_foreground };
      case "muted":
        return { background: c.muted, color: c.foreground };
      case "tinted":
        return { background: withAlpha(c.primary, 0.12), color: c.foreground };
      case "outline":
        return { background: c.background, color: c.foreground, border: c.border };
      case "ghost":
        return { color: c.foreground };
      case "destructive":
        return { background: withAlpha(c.destructive, 0.1), color: c.destructive };
      default:
        return { background: c.primary, color: c.primary_foreground };
    }
  });
  const ghost = () => variant() === "ghost";
  const ink = inked(props, () => ({ color: look().color, fontSize: 14, lineHeight: undefined, lineHeightRatio: 1.625 }));
  const end = () => props.node().props.alignment === "end";
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{
        flexDirection: "column",
        alignItems: end() ? "flex-end" : "flex-start",
        alignSelf: end() ? "flex-end" : "flex-start",
        flexShrink: 0,
        minWidth: 0,
        maxWidth: ghost() ? "100%" : "80%",
        ...props.frame.style,
      }}
    >
      <View
        style={{
          flexDirection: "column",
          maxWidth: "100%",
          minWidth: 0,
          borderRadius: ghost() ? 0 : 16,
          borderWidth: ghost() ? 0 : 1,
          borderColor: look().border ?? "#00000000",
          backgroundColor: look().background,
          paddingLeft: ghost() ? 0 : 12,
          paddingRight: ghost() ? 0 : 12,
          paddingTop: ghost() ? 0 : 8,
          paddingBottom: ghost() ? 0 : 8,
        }}
      >
        <Kids of={() => props.node().kids} ink={ink} />
      </View>
    </View>
  );
}

function MarkerView(props: DrawProps) {
  const p = () => props.node().props;
  const variant = () => (p().variant as (typeof MARKERS)[number] | undefined) ?? "plain";
  const loading = () => p().loading === true;
  const shimmer = () => loading() && p().loading_style === "shimmer";
  const ink = inked(props, () => ({ color: colors().muted_foreground, fontSize: 14, lineHeight: undefined, lineHeightRatio: 1.5 }));
  const line = (): ViewStyle => ({ flexGrow: 1, flexShrink: 1, flexBasis: 0, minWidth: 0, height: 1, backgroundColor: colors().border });
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      accessibilityState={{ busy: loading() }}
      style={{
        flexDirection: "row",
        alignItems: "center",
        width: "100%",
        flexShrink: 0,
        minHeight: 16,
        columnGap: 8,
        ...(variant() === "border" ? { borderBottomWidth: 1, borderColor: colors().border, paddingBottom: 8 } : null),
        ...props.frame.style,
      }}
    >
      <If when={variant() === "separator"}>
        <View style={{ ...line(), marginRight: 4 }} />
      </If>
      <If when={loading() && !shimmer()}>
        <View style={{ width: 16, height: 16, flexShrink: 0, alignItems: "center", justifyContent: "center" }}>
          <LoaderIcon size={12} color={ink().color as string} />
        </View>
      </If>
      <View
        style={{
          flexDirection: "row",
          alignItems: "center",
          flexShrink: 1,
          minWidth: 0,
          columnGap: 8,
          ...(shimmer() ? { animationName: "pulse", animationDuration: 2000, animationIterationCount: "infinite" } : null),
        }}
      >
        <Kids of={() => props.node().kids} ink={ink} />
      </View>
      <If when={variant() === "separator"}>
        <View style={{ ...line(), marginLeft: 4 }} />
      </If>
    </View>
  );
}

function MessageView(props: DrawProps) {
  const end = () => props.node().props.alignment === "end";
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{
        flexDirection: "column",
        alignItems: end() ? "flex-end" : "flex-start",
        width: "100%",
        flexShrink: 0,
        minWidth: 0,
        rowGap: 10,
        ...props.frame.style,
      }}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

const FRAME_MS = 50;

function ShimmerView(props: DrawProps) {
  const p = () => props.node().props;
  const chars = computed(() => Array.from(p().text as string));
  const duration = () => Math.max(1, (p().duration_ms as number | undefined) ?? 2000);
  const spread = () => Math.min(1, Math.max(0.05, (p().spread as number | undefined) ?? 0.3));
  const elapsed = signal(0);
  effect(() => {
    const once = p().once === true;
    const length = duration();
    const start = Date.now();
    const id = setInterval(() => {
      const passed = Date.now() - start;
      elapsed.set(once ? Math.min(passed, length) : passed % length);
      if (once && passed >= length) clearInterval(id);
    }, FRAME_MS);
    cleanup(() => clearInterval(id));
  });
  // 文字保持继承的原色，扫过的高光带向背景色淡化（gpui 同款叠层，峰值处约剩四成）。
  const shade = (index: number) => {
    const at = chars().length > 1 ? index / (chars().length - 1) : 0.5;
    const progress = p().reverse === true ? 1 - elapsed() / duration() : elapsed() / duration();
    const center = progress * (1 + 2 * spread()) - spread();
    return withAlpha((props.ink().color as string | undefined) ?? colors().foreground, 1 - 0.6 * Math.max(0, 1 - Math.abs(at - center) / spread()));
  };
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      accessibilityLabel={p().text as string}
      style={{ flexShrink: 1, minWidth: 0, ...props.frame.style }}
    >
      <Text style={label(props.ink())}>
        <Each of={chars().map((char, index) => ({ char, index }))} key={(entry) => `${entry.index}:${entry.char}`}>
          {(entry) => <Text style={{ color: shade(entry().index) }}>{entry().char}</Text>}
        </Each>
      </Text>
    </View>
  );
}

const attachment = component("component.Attachment", {
  draw: AttachmentView,
  methods: {
    status: set("status", (v) => oneOf(STATUSES, v, "Attachment.status")),
    axis: set("axis", (v) => oneOf(AXES, v, "Attachment.axis")),
    size: sizeMethod("Attachment"),
  },
});
const bubble = component("component.Bubble", {
  draw: BubbleView,
  methods: {
    alignment: set("alignment", (v) => oneOf(ALIGNMENTS, v, "Bubble.alignment")),
    variant: set("variant", (v) => oneOf(BUBBLES, v, "Bubble.variant")),
  },
});
const marker = component("component.Marker", {
  draw: MarkerView,
  methods: {
    variant: set("variant", (v) => oneOf(MARKERS, v, "Marker.variant")),
    loading: set("loading", (v) => bool(v, "Marker.loading expects one boolean")),
    loading_style: set("loading_style", (v) => oneOf(LOADING_STYLES, v, "Marker.loading_style")),
  },
});
const message = component("component.Message", {
  draw: MessageView,
  methods: { alignment: set("alignment", (v) => oneOf(ALIGNMENTS, v, "Message.alignment")) },
});
const shimmer = component("component.ShimmerText", {
  draw: ShimmerView,
  methods: {
    child: noChildren("ShimmerText does not accept children"),
    id: function (this: Element, value: unknown) {
      this.node.key = filled(value, "ShimmerText.id expects a non-empty stable id");
      return this;
    },
    duration_ms: set("duration_ms", (v) => finite(v, "ShimmerText.duration_ms expects a finite non-negative duration", 0)),
    spread: set("spread", (v) => finite(v, "ShimmerText.spread expects a finite f32 fraction")),
    reverse: set("reverse", (v) => bool(v, "ShimmerText.reverse expects one boolean")),
    once: set("once", (v) => bool(v, "ShimmerText.once expects one boolean")),
  },
});

provide("gpui-component", {
  Attachment: { new: (id: unknown) => attachment(filled(id, "Attachment expects a non-empty stable id")) },
  Bubble: { new: () => bubble() },
  Marker: { new: (id: unknown) => marker(filled(id, "Marker expects a non-empty stable id")) },
  Message: { new: () => message() },
  ShimmerText: {
    new: (text: unknown) => {
      const element = shimmer();
      element.node.props.text = str(text, "ShimmerText expects text");
      return element;
    },
  },
});
