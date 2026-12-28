// 着色图标：`tintColor` 跟随主题。
import { Image } from "nsh";
import { GLYPHS } from "./common";

export function Glyph(props: { name: keyof typeof GLYPHS; color: string; size?: number }) {
  return (
    <Image
      src={GLYPHS[props.name]}
      accessibilityElementsHidden
      style={{ width: props.size ?? 16, height: props.size ?? 16, flexShrink: 0, tintColor: props.color }}
    />
  );
}
