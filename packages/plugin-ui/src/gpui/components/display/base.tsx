// `gpui-base` 的无样式部件:`Link` / `TextView` / `Progress` 三件 / `Avatar` 三件。
import { computed, Image, Scroll, signal, View, type ViewStyle } from "nsh";
import { TextView } from "nsh/base";
import { resolveAsset } from "../../assets";
import type { Element, Node } from "../../element";
import { Kids } from "../../render/draw";
import { call, once, pointer, signatureOf } from "../../render/events";
import { splitStyle } from "../../render/text";
import { colors } from "../../theme";
import { component, type DrawProps, elementId, listen, provide } from "../registry";
import { bool, filled, finite, set, str } from "./args";
import { checkHref, openUrl } from "./links";

function LinkView(props: DrawProps) {
  const p = () => props.node().props;
  const disabled = () => p().disabled === true;
  const press = (e: Parameters<typeof pointer>[0] & { clickCount: number }) => {
    // 链接阻止冒泡：占掉这次点击，祖先的 `on_click` 不再触发。
    if (!once(`on_click@${signatureOf(e)}`) || disabled()) return;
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
      style={props.frame.style}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
      focusStyle={props.frame.focusStyle}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

function RichTextView(props: DrawProps & { format: "markdown" | "html" }) {
  const p = () => props.node().props;
  const source = () => p().source as string;
  const press = (url: string) => {
    const node = props.node();
    const handler = node.on.on_link_click;
    if (handler) call(node, "on_link_click", handler, url);
    else openUrl(url);
  };
  const body = () => (
    <TextView
      markdown={props.format === "markdown" ? source() : undefined}
      html={props.format === "html" ? source() : undefined}
      selectable={p().selectable === true}
      onLinkPress={(e) => press(e.url)}
      style={{ ...splitStyle(props.ink()).text, width: "100%" } as ViewStyle}
    />
  );
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{ width: "100%", flexShrink: 1, minWidth: 0, ...props.frame.style }}
    >
      <If when={p().scrollable === true} else={body()}>
        <Scroll style={{ flexGrow: 1, flexShrink: 1, minHeight: 0 }}>{body()}</Scroll>
      </If>
    </View>
  );
}

function ProgressView(props: DrawProps) {
  const p = () => props.node().props;
  const value = () => (p().value === undefined ? undefined : Math.min(100, Math.max(0, p().value as number)));
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      role="progressbar"
      accessibilityLabel={p().accessibility_label as string | undefined}
      accessibilityValue={p().indeterminate === true ? {} : { min: 0, max: 100, now: value() ?? 0 }}
      style={props.frame.style}
      hoverStyle={props.frame.hoverStyle}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

/** 轨道、指示条:只有样式和子元素。 */
function PartView(props: DrawProps) {
  return (
    <View testID={props.frame.testID} style={props.frame.style}>
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

const last = (node: Node, slot: string): Node | undefined => node.slots[slot]?.at(-1);

function AvatarView(props: DrawProps) {
  const failed = signal("");
  const picture = computed(() => {
    const image = last(props.node(), "image");
    return image?.kind === "base.AvatarImage" ? image : undefined;
  });
  const path = () => picture()?.props.path as string | undefined;
  const shown = () => path() !== undefined && failed() !== path();
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{ flexShrink: 0, alignItems: "center", justifyContent: "center", ...props.frame.style }}
    >
      <If
        when={shown()}
        else={
          <Kids
            of={() => {
              const fallback = last(props.node(), "fallback");
              return fallback ? [fallback] : [];
            }}
            ink={props.ink}
          />
        }
      >
        <Image
          src={resolveAsset(path()!)}
          onError={() => failed.set(path()!)}
          style={{ objectFit: "cover", ...(splitStyle(picture()!.style).box as ViewStyle) }}
        />
      </If>
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

/** 插槽部件当普通子元素用时什么都不画，与源码一致。 */
function FallbackView(props: DrawProps) {
  return (
    <If when={props.node().claimed}>
      <View
        testID={props.frame.testID}
        style={{ alignItems: "center", justifyContent: "center", backgroundColor: colors().muted, ...props.frame.style }}
      >
        <Kids of={() => props.node().kids} ink={props.ink} />
      </View>
    </If>
  );
}

const link = component("base.Link", {
  draw: LinkView,
  methods: {
    href: set("href", checkHref),
    disabled: set("disabled", (v) => bool(v ?? true, "Link.disabled expects a boolean")),
    on_click: listen("on_click"),
  },
});
const textViews = {
  markdown: component("base.TextView.markdown", { draw: (props) => <RichTextView {...props} format="markdown" /> }),
  html: component("base.TextView.html", { draw: (props) => <RichTextView {...props} format="html" /> }),
};
const progress = component("base.Progress", {
  draw: ProgressView,
  methods: { value: set("value", (v) => finite(v, "value(value) expects a finite number")) },
});
const track = component("base.ProgressTrack", { draw: PartView });
const indicator = component("base.ProgressIndicator", { draw: PartView });
const avatar = component("base.Avatar", { draw: AvatarView });
const avatarImage = component("base.AvatarImage", { draw: () => <View /> });
const avatarFallback = component("base.AvatarFallback", { draw: FallbackView });

const textView = (format: "markdown" | "html") => (id: unknown, content: unknown) => {
  const usage = `TextView.${format}(id, ${format}) expects two strings`;
  const element: Element = textViews[format](filled(id, usage));
  element.node.props.source = str(content, usage);
  return element;
};

provide("gpui-base", {
  Link: { new: (id: unknown) => link(elementId(id)) },
  TextView: { markdown: textView("markdown"), html: textView("html") },
  Progress: { new: (id: unknown) => progress(elementId(id)) },
  ProgressTrack: { new: () => track() },
  ProgressIndicator: { new: () => indicator() },
  Avatar: { new: () => avatar() },
  AvatarImage: {
    new: (path: unknown) => {
      const element = avatarImage();
      element.node.props.path = str(path, "AvatarImage.new(path) expects a path string");
      return element;
    },
  },
  AvatarFallback: { new: () => avatarFallback() },
});
