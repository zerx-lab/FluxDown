// 文本与媒体节点：text / heading / markdown / code / link / image。
import type { TextStyle } from "nsh";
import { computed, Image, signal, Text, View } from "nsh";
import { Link, TextView } from "nsh/base";
import type { ViewNode } from "../protocol";
import { theme } from "../ui";
import { TOUCH_TARGET, touch } from "../ui/responsive";
import { usePortable } from "./context";
import { isImageDataUrl, resourceId } from "./images";
import { bool, num, str } from "./props";
import { toneColor } from "./tones";

type Props = { node: () => ViewNode };

const WEIGHT: Record<string, TextStyle["fontWeight"]> = { medium: "500", semibold: "600" };

export function TextNode(props: Props) {
  const size = () => {
    const name = str(props.node().p, "size");
    return theme().text[name === "xs" || name === "md" || name === "lg" || name === "xl" ? name : "sm"];
  };
  return (
    <Text
      style={{
        ...size(),
        ...(bool(props.node(), "truncate") ? { numberOfLines: 1 } : {}),
        color: toneColor(props.node().p?.tone ?? "neutral"),
        fontWeight: WEIGHT[str(props.node().p, "weight")] ?? "400",
        ...(bool(props.node(), "mono") ? { fontFamily: theme().mono } : {}),
      }}
    >
      {str(props.node().p, "text")}
    </Text>
  );
}

export function HeadingNode(props: Props) {
  const level = () => num(props.node(), "level") ?? 2;
  return (
    <Text
      role="header"
      accessibilityLevel={level()}
      style={{
        ...theme().text[level() === 1 ? "xl" : level() === 3 ? "md" : "lg"],
        fontWeight: level() === 1 ? "700" : "600",
        color: theme().color.foreground,
      }}
    >
      {str(props.node().p, "text")}
    </Text>
  );
}

export function MarkdownNode(props: Props) {
  const { bridge } = usePortable();
  return (
    <TextView
      markdown={str(props.node().p, "text")}
      selectable
      style={{ alignSelf: "stretch", gap: theme().space.sm }}
      styles={{
        paragraph: { ...theme().text.sm, color: theme().color.foreground },
        listItem: { ...theme().text.sm, color: theme().color.foreground },
        codeBlock: {
          fontFamily: theme().mono,
          padding: theme().space.sm,
          borderRadius: theme().radius.md,
          backgroundColor: theme().color.muted,
        },
        link: { color: theme().color.accentText },
      }}
      onLinkPress={({ url }) => {
        if (/^(https?|mailto):/i.test(url)) bridge.post("fluxdown.openUrl", { url });
      }}
    />
  );
}

export function CodeNode(props: Props) {
  return (
    <View
      style={{
        alignSelf: "stretch",
        padding: theme().space.sm,
        borderRadius: theme().radius.md,
        backgroundColor: theme().color.muted,
      }}
    >
      <Text
        style={{ ...theme().text.sm, fontFamily: theme().mono, color: theme().color.foreground, userSelect: "text" }}
      >
        {str(props.node().p, "text")}
      </Text>
    </View>
  );
}

export function LinkNode(props: Props) {
  const { bridge } = usePortable();
  const href = () => str(props.node().p, "href");
  const look = () => ({ ...theme().text.sm, color: theme().color.accentText, textDecorationLine: "underline" as const });
  return (
    <If
      when={/^https?:\/\//.test(href())}
      else={<Text style={look()}>{str(props.node().p, "text")}</Text>}
    >
      <Link
        href={href()}
        openWith="app"
        onOpen={() => bridge.post("fluxdown.openUrl", { url: href() })}
        style={{ alignSelf: "flex-start", ...(touch() ? { minHeight: TOUCH_TARGET, justifyContent: "center" } : {}) }}
        focusVisibleStyle={{ boxShadow: `0 0 0 2px ${theme().color.ring}` }}
      >
        <Text style={look()}>{str(props.node().p, "text")}</Text>
      </Link>
    </If>
  );
}

export function ImageNode(props: Props) {
  const { session } = usePortable();
  const src = computed(() => str(props.node().p, "src"));
  const url = () => {
    const source = src();
    const id = resourceId(source);
    if (id) return session.images.url(id)();
    return isImageDataUrl(source) ? source : null;
  };
  const alt = () => str(props.node().p, "alt");
  return (
    <If
      when={url()}
      else={<Text style={{ ...theme().text.xs, color: theme().color.mutedForeground }}>{alt()}</Text>}
    >
      {(source) => <Picture src={source()} alt={alt()} width={num(props.node(), "width")} height={num(props.node(), "height")} />}
    </If>
  );
}

/** 未给尺寸时按图片像素尺寸显示，超宽时等比缩小。 */
function Picture(props: { src: string; alt: string; width?: number; height?: number }) {
  const natural = signal<{ width: number; height: number } | null>(null);
  const failed = signal("");
  const size = () => {
    const pixels = natural();
    const ratio = pixels && pixels.height > 0 ? pixels.width / pixels.height : undefined;
    const width = props.width ?? (props.height !== undefined && ratio ? props.height * ratio : pixels?.width);
    // 宽高都定下来后只给宽和比例，超宽收窄时高度跟着缩。
    if (width && ratio) return { width, maxWidth: "100%" as const, aspectRatio: width / (props.height ?? width / ratio) };
    // 像素尺寸未知时不写 0：零尺寸的图片有的平台不会去解码。
    return { maxWidth: "100%" as const, ...(width ? { width } : {}), ...(props.height ? { height: props.height } : {}) };
  };
  return (
    <If
      when={failed() !== props.src}
      else={<Text style={{ ...theme().text.xs, color: theme().color.mutedForeground }}>{props.alt}</Text>}
    >
      <Image
        src={props.src}
        accessibilityLabel={props.alt}
        accessible={props.alt !== ""}
        onLoad={({ size: pixels }) => natural.set(pixels)}
        onError={() => failed.set(props.src)}
        style={{ alignSelf: "flex-start", objectFit: "contain", ...size() }}
      />
    </If>
  );
}
