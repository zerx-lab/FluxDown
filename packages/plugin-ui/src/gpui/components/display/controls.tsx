// `Badge` / `Tag` / `Link`（component）/ `Kbd` / `LiveRegion`。
import { Text, View, type ViewStyle } from "nsh";
import { withAlpha } from "../../../ui";
import type { Element } from "../../element";
import { Kids } from "../../render/draw";
import { call, once, pointer, signatureOf } from "../../render/events";
import { colors } from "../../theme";
import { component, type DrawProps, elementId, listen, provide } from "../registry";
import { bool, flag, integer, noChildren, oneOf, set, sizeMethod, type Size, str } from "./args";
import { formatKeystroke } from "./keys";
import { checkHref, openUrl } from "./links";
import { inked, isDefaultLight, label, radius, semantic, type SemanticTone } from "./look";
import { parseColor } from "./palette";

const BADGES: Record<Size, { dot: number; font: number; top: number; overhang: number }> = {
  xsmall: { dot: 6, font: 8, top: -4, overhang: 4 },
  small: { dot: 6, font: 8, top: -4, overhang: 4 },
  medium: { dot: 6, font: 10, top: -3, overhang: 3 },
  large: { dot: 8, font: 14, top: 2, overhang: 1 },
};
const TAG_VARIANTS = ["primary", "secondary", "danger", "success", "warning", "info"] as const;

function BadgeView(props: DrawProps) {
  const p = () => props.node().props;
  const metrics = () => BADGES[(p().size as Size | undefined) ?? "medium"];
  const dot = () => p().badge === "dot";
  const count = () => (p().count as number | undefined) ?? 0;
  const max = () => (p().max as number | undefined) ?? 99;
  const shown = () => (count() > max() ? `${max()}+` : String(count()));
  const background = () => (p().color as string | undefined) ?? colors().destructive;
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{ flexShrink: 0, flexDirection: "column", ...props.frame.style }}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
      <If when={dot()}>
        <View
          testID="gpui-badge-dot"
          style={{ position: "absolute", top: 0, right: 0, width: metrics().dot, height: metrics().dot, borderRadius: 9999, backgroundColor: background() }}
        />
      </If>
      <If when={!dot() && count() > 0}>
        <View
          style={{
            position: "absolute",
            top: metrics().top,
            right: 0 - metrics().overhang * shown().length,
            alignItems: "center",
            justifyContent: "center",
            minWidth: metrics().font + 4,
            paddingLeft: 2,
            paddingRight: 2,
            paddingTop: 2,
            paddingBottom: 2,
            borderRadius: 9999,
            backgroundColor: background(),
          }}
        >
          <Text style={{ color: "#ffffff", fontSize: metrics().font, lineHeight: metrics().font, numberOfLines: 1 }}>{shown()}</Text>
        </View>
      </If>
    </View>
  );
}

/** 暗色主题的成功 / 警告色很亮，白字看不清，按亮度换深字。 */
function readableOn(background: string): string {
  const [r, g, b] = [1, 3, 5].map((at) => (parseInt(background.slice(at, at + 2), 16) / 255) ** 2.2) as [number, number, number];
  return 0.2126 * r + 0.7152 * g + 0.0722 * b > 0.35 ? "#18181b" : "#ffffff";
}

function tagColors(variant: (typeof TAG_VARIANTS)[number], outline: boolean) {
  const c = colors();
  const toned = (tone: SemanticTone): [string, string] => {
    const fill = semantic(tone);
    return [fill, isDefaultLight(tone) ? "#fafafa" : readableOn(fill)];
  };
  const [fill, on] =
    variant === "primary"
      ? [c.primary, c.primary_foreground]
      : variant === "secondary"
        ? [c.secondary, c.secondary_foreground]
        : variant === "danger"
          ? [c.destructive, c.destructive_foreground]
          : toned(variant);
  const secondary = variant === "secondary";
  return {
    background: outline ? "#00000000" : fill,
    color: outline ? (secondary ? c.muted_foreground : fill) : on,
    border: secondary ? c.border : fill,
  };
}

function TagView(props: DrawProps) {
  const p = () => props.node().props;
  const size = () => (p().size as Size | undefined) ?? "medium";
  const small = () => size() === "xsmall" || size() === "small";
  const look = () => tagColors((p().variant as (typeof TAG_VARIANTS)[number] | undefined) ?? "secondary", p().outline === true);
  const ink = inked(props, () => ({
    color: look().color,
    fontSize: small() ? 10 : size() === "large" ? 14 : 12,
    lineHeight: undefined,
    lineHeightRatio: 1.25,
  }));
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{
        flexDirection: "row",
        alignItems: "center",
        flexShrink: 1,
        minWidth: 0,
        maxWidth: "100%",
        columnGap: 4,
        paddingLeft: small() ? 6 : 10,
        paddingRight: small() ? 6 : 10,
        paddingTop: small() ? 2 : 4,
        paddingBottom: small() ? 2 : 4,
        borderWidth: 1,
        borderColor: look().border,
        backgroundColor: look().background,
        borderRadius: p().rounded_full === true ? 9999 : small() ? radius().md / 2 : radius().md,
        ...props.frame.style,
      }}
      hoverStyle={props.frame.hoverStyle}
    >
      <Kids of={() => props.node().kids} ink={ink} />
    </View>
  );
}

function LinkView(props: DrawProps) {
  const p = () => props.node().props;
  const disabled = () => p().disabled === true;
  const ink = inked(props, () => ({ color: colors().primary, underline: true, textDecorationColor: withAlpha(colors().primary, 0.5) }));
  const press = (e: Parameters<typeof pointer>[0] & { clickCount: number }) => {
    const signature = signatureOf(e);
    // 链接阻止冒泡：占掉这次点击，祖先的 `on_click` 不再触发。
    if (!once(`on_click@${signature}`) || disabled()) return;
    const node = props.node();
    if (typeof node.props.href === "string") openUrl(node.props.href);
    if (node.on.on_click) call(node, "on_click", node.on.on_click, { click_count: e.clickCount, ...pointer(e, undefined) });
  };
  return (
    <View
      {...props.frame.events}
      role="link"
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      disabled={disabled()}
      accessibilityLabel={p().accessibility_label as string | undefined}
      accessibilityState={{ disabled: disabled() }}
      onPress={press}
      style={{ flexDirection: "row", alignItems: "center", flexShrink: 1, minWidth: 0, opacity: disabled() ? 0.5 : 1, ...props.frame.style }}
      hoverStyle={disabled() ? undefined : ({ opacity: 0.8, ...props.frame.hoverStyle } as ViewStyle)}
      activeStyle={disabled() ? undefined : ({ opacity: 0.6, ...props.frame.activeStyle } as ViewStyle)}
      focusVisibleStyle={{ boxShadow: `0 0 0 2px ${colors().ring}` }}
    >
      <Kids of={() => props.node().kids} ink={ink} />
    </View>
  );
}

function KbdView(props: DrawProps) {
  const p = () => props.node().props;
  const keycap = () => p().appearance !== false;
  const outline = () => p().outline === true;
  const ink = inked(props, () => (keycap() ? { color: colors().muted_foreground, fontSize: 12, lineHeight: 12, textAlign: "center" } : {}));
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{ flexDirection: "row", alignItems: "center", flexShrink: 0, columnGap: 4, ...props.frame.style }}
    >
      <View
        style={
          keycap()
            ? {
                alignItems: "center",
                minWidth: 20,
                paddingLeft: 4,
                paddingRight: 4,
                paddingTop: 3,
                paddingBottom: 3,
                borderRadius: radius().md / 2,
                borderWidth: 1,
                borderColor: outline() ? colors().border : "#00000000",
                backgroundColor: outline() ? colors().background : colors().muted,
              }
            : {}
        }
      >
        <Text style={label(ink())}>{p().text as string}</Text>
      </View>
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

function LiveRegionView(props: DrawProps) {
  const p = () => props.node().props;
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      role="status"
      accessibilityLiveRegion={p().assertive === true ? "assertive" : "polite"}
      style={{ flexShrink: 1, minWidth: 0, ...props.frame.style }}
    >
      <Text style={label(props.ink())}>{p().text as string}</Text>
    </View>
  );
}

const BADGE_COLOR = "Badge.color";
const badge = component("component.Badge", {
  draw: BadgeView,
  methods: {
    dot: function (this: Element) {
      this.node.props.badge = "dot";
      return this;
    },
    count: function (this: Element, value: unknown) {
      this.node.props.count = integer(value, "Badge.count expects a non-negative integer");
      this.node.props.badge = "number";
      return this;
    },
    max: set("max", (v) => integer(v, "Badge.max expects a non-negative integer")),
    color: set("color", (v) => parseColor(v, BADGE_COLOR)),
    size: sizeMethod("Badge"),
  },
});
const tag = component("component.Tag", {
  draw: TagView,
  methods: {
    variant: set("variant", (v) => oneOf(TAG_VARIANTS, v, "Tag.variant")),
    outline: flag("outline"),
    rounded_full: flag("rounded_full"),
    size: sizeMethod("Tag"),
  },
});
const link = component("component.Link", {
  draw: LinkView,
  methods: {
    href: set("href", checkHref),
    disabled: set("disabled", (v) => bool(v, "Link.disabled expects one boolean")),
    on_click: listen("on_click"),
  },
});
const kbd = component("component.Kbd", {
  draw: KbdView,
  methods: { appearance: set("appearance", (v) => bool(v, "Kbd.appearance expects one boolean")), outline: flag("outline") },
});
const liveRegion = component("component.LiveRegion", {
  draw: LiveRegionView,
  methods: { assertive: flag("assertive"), child: noChildren("LiveRegion does not accept children; pass its text to the constructor") },
});

provide("gpui-component", {
  Badge: { new: () => badge() },
  Tag: { new: () => tag() },
  Link: { new: (id: unknown) => link(elementId(id)) },
  Kbd: {
    new: (keystroke: unknown) => {
      const element = kbd();
      element.node.props.text = formatKeystroke(keystroke);
      return element;
    },
  },
  LiveRegion: {
    new: (id: unknown, text: unknown) => {
      const element = liveRegion(elementId(id));
      element.node.props.text = str(text, "LiveRegion expects a string id and a string text");
      return element;
    },
  },
});
