// 站点标记：网页图标取不到，用站点名的第一个字区分。只作装饰，读屏跳过。
import type { JSX } from "nsh";
import { View } from "nsh";
import { Text } from "../../../ui";
import { siteOf } from "../address";

export function SiteMark(props: { url: string; size: "row" | "tile" }): JSX.Element {
  // 按字符取：有些文字占两个编码单元。
  const letter = () => ([...siteOf(props.url)][0] ?? "").toUpperCase();
  return (
    <View
      class={`shrink-0 items-center justify-center bg-muted ${props.size === "tile" ? "size-14 rounded-container" : "size-8 rounded-inset"}`}
      accessibilityElementsHidden
    >
      <Text variant={props.size === "tile" ? "heading" : "meta"} weight="strong" tone="muted" maxScale={1.3}>
        {letter()}
      </Text>
    </View>
  );
}
