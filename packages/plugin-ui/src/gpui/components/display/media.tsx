// `Icon` / `Text` / `Image` / `Avatar`。
import { computed, Image, signal, Text, View } from "nsh";
import { resolveAsset } from "../../assets";
import type { Element } from "../../element";
import { Kids } from "../../render/draw";
import { colors, theme } from "../../theme";
import { component, type DrawProps, provide } from "../registry";
import { finite, noChildren, set, sizeMethod, type Size, str } from "./args";
import { Glyph } from "./glyph";
import { label } from "./look";
import { oklchHex, parseColor } from "./palette";

const ICON_SIZES: Record<Size, number> = { xsmall: 12, small: 14, medium: 16, large: 24 };
const AVATAR_SIZES: Record<Size, number> = { xsmall: 16, small: 24, medium: 48, large: 80 };
const AVATAR_TEXT: Record<Size, number> = { xsmall: 10.4, small: 12, medium: 14, large: 30 };

/** 资源路径限定在插件目录内；`strict` 额外拒绝网址（`Image`）。 */
function assetPath(value: unknown, owner: string, strict: boolean): string {
  const path = str(value, `${owner} expects one asset path string`).trim();
  if (!path) throw new TypeError(`${owner} path must not be empty`);
  const escapes = path.startsWith("/") || path.split("/").includes("..");
  if (escapes || (strict && /[:\\]/.test(path)))
    throw new TypeError(`${owner} path must stay inside the application asset root${strict ? "; URLs are not accepted" : ""}`);
  return path;
}

function IconView(props: DrawProps) {
  const p = () => props.node().props;
  const size = () => ICON_SIZES[(p().size as Size | undefined) ?? "medium"];
  const color = () => (p().color as string | undefined) ?? (props.ink().color as string);
  const spin = () => (p().rotate === undefined ? undefined : `rotate(${p().rotate as number}rad)`);
  return (
    <Image
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      src={resolveAsset(p().path as string)}
      accessibilityLabel={p().accessibility_label as string | undefined}
      style={{ width: size(), height: size(), flexShrink: 0, tintColor: color(), transform: spin(), ...props.frame.style }}
    />
  );
}

function TextView(props: DrawProps) {
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{ flexShrink: 1, minWidth: 0, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
    >
      <Text style={label(props.ink())}>{props.node().props.text as string}</Text>
    </View>
  );
}

function ImageView(props: DrawProps) {
  return (
    <Image
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      src={resolveAsset(props.node().props.path as string)}
      accessibilityLabel={props.node().props.accessibility_label as string | undefined}
      style={{ objectFit: "contain", flexShrink: 1, maxWidth: "100%", ...props.frame.style }}
    />
  );
}

/** 首字母取前两个词的首字；只有一个词时取它的前两个字。 */
export function initials(name: string): string {
  const words = name.split(" ").flatMap((word) => [...word].slice(0, 1));
  const short = words.length === 1 ? [...name].slice(0, 2) : words.slice(0, 2);
  return short.join("").toUpperCase();
}

const U64 = (1n << 64n) - 1n;
const FX_K = 0xf1357aea2e62a9c5n;

/**
 * `gpui::hash(&SharedString)`，即 64 位 rustc-hash 2 对字符串字节与结尾 `0xff` 的散列。
 * 缩写至多两个字符（不超过 16 字节），只需它的短串分支。
 */
function gpuiHash(value: string): bigint {
  const bytes = new TextEncoder().encode(value);
  const length = bytes.length;
  const word = (start: number, size: number) => {
    let out = 0n;
    for (let i = start + size - 1; i >= start; i--) out = (out << 8n) | BigInt(bytes[i]!);
    return out;
  };
  let s0 = 0x243f6a8885a308d3n;
  let s1 = 0x13198a2e03707344n;
  if (length >= 4) {
    const size = length >= 8 ? 8 : 4;
    s0 ^= word(0, size);
    s1 ^= word(length - size, size);
  } else if (length > 0) {
    s0 ^= BigInt(bytes[0]!);
    s1 ^= (BigInt(bytes[length - 1]!) << 8n) | BigInt(bytes[length >> 1]!);
  }
  const full = s0 * s1;
  const mixed = (full & U64) ^ (full >> 64n) ^ BigInt(length);
  const hash = ((((mixed * FX_K) & U64) + 0xffn) * FX_K) & U64;
  return ((hash << 26n) | (hash >> 38n)) & U64;
}

/** 同一缩写恒得同一色相（与原生同一算法），12 档固定明度与彩度。 */
function identityColors(short: string, dark: boolean) {
  const hue = Number(gpuiHash(short) % 12n) * 30;
  return dark
    ? { background: oklchHex(0.3, 0.05, hue), foreground: oklchHex(0.82, 0.11, hue), border: oklchHex(0.36, 0.06, hue) }
    : { background: oklchHex(0.97, 0.032, hue), foreground: oklchHex(0.5, 0.145, hue), border: oklchHex(0.89, 0.05, hue) };
}

function AvatarView(props: DrawProps) {
  const p = () => props.node().props;
  const size = () => (p().size as Size | undefined) ?? "medium";
  const side = () => AVATAR_SIZES[size()];
  const name = () => p().name as string | undefined;
  const short = () => (name() === undefined ? "" : initials(name()!));
  // 两个全角字宽约 2em，小尺寸下按边长缩字，避免挤出圆框。
  const fontSize = () => (/[\u2e80-\uffef]/.test(short()) ? Math.min(AVATAR_TEXT[size()], side() * 0.38) : AVATAR_TEXT[size()]);
  const identity = computed(() => (name() === undefined ? undefined : identityColors(short(), theme().is_dark)));
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      role={name() === undefined ? undefined : "image"}
      accessibilityLabel={name()}
      style={{
        width: side(),
        height: side(),
        flexShrink: 0,
        alignItems: "center",
        justifyContent: "center",
        overflow: "hidden",
        borderRadius: 9999,
        borderWidth: 1,
        borderColor: identity()?.border ?? colors().border,
        backgroundColor: identity()?.background ?? colors().secondary,
        ...props.frame.style,
      }}
    >
      <If when={name() !== undefined} else={<Glyph name="user" size={Math.round(side() * 0.6)} color={colors().muted_foreground} />}>
        <Text style={{ color: identity()?.foreground, fontSize: fontSize(), fontWeight: size() === "large" ? "600" : "400" }}>
          {short()}
        </Text>
      </If>
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

const icon = component("component.Icon", {
  draw: IconView,
  methods: {
    size: sizeMethod("Icon"),
    color: set("color", (v) => parseColor(v, "Icon.color")),
    rotate: set("rotate", (v) => finite(v, "Icon.rotate expects one finite number of radians")),
    child: noChildren("Icon does not accept children"),
  },
});
const text = component("component.Text", {
  draw: TextView,
  methods: { child: noChildren("Text does not accept children; pass its content to Text(value)") },
});
const image = component("component.Image", { draw: ImageView, methods: { child: noChildren("Image does not accept children") } });
const avatar = component("component.Avatar", {
  draw: AvatarView,
  methods: {
    name: set("name", (v) => str(v, "Avatar.name expects a string")),
    size: sizeMethod("Avatar"),
    child: noChildren("Avatar does not accept children"),
  },
});

const withPath = (create: () => Element, path: string): Element => {
  const element = create();
  element.node.props.path = path;
  return element;
};

provide("gpui-component", {
  Icon: { new: (path: unknown) => withPath(icon, assetPath(path, "Icon", false)) },
  Text: {
    new: (value: unknown) => {
      const element = text();
      element.node.props.text = str(value, "Text(value) expects one string");
      return element;
    },
  },
  Image: { new: (path: unknown) => withPath(image, assetPath(path, "Image", true)) },
  Avatar: { new: () => avatar() },
});
