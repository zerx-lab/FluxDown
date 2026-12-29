// 内置 lucide 图标：按名字取自 `icons.gen.ts`，以 tintColor 跟随主题。
import { Image } from "nsh";
import { resolveAsset } from "../../assets";

export function Glyph(props: { name: string; color: string; size?: number }) {
  return (
    <Image
      src={resolveAsset(`icons/${props.name}.svg`)}
      accessibilityElementsHidden
      style={{ width: props.size ?? 16, height: props.size ?? 16, flexShrink: 0, tintColor: props.color }}
    />
  );
}
