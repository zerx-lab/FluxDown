// 基本元素：`div` / `h_flex` / `v_flex` / `svg` / `image`。
import { Image, type ViewStyle } from "nsh";
import { resolveAsset } from "../assets";
import { blank, Element } from "../element";
import { NULLARY_STYLES } from "../style";
import { component, type DrawProps, provide } from "./registry";

function ImageView(props: DrawProps & { tinted: boolean }) {
  return (
    <Image
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      src={resolveAsset(props.node().props.path as string)}
      accessibilityLabel={props.node().props.accessibility_label as string | undefined}
      style={{
        flexShrink: 1,
        objectFit: "contain",
        // svg() 用文字色着色，与 gpui 一致。
        ...(props.tinted ? { tintColor: props.ink().color as string } : null),
        ...(props.frame.style as ViewStyle),
      }}
    />
  );
}

const svgElement = component("kit.svg", { draw: (props) => <ImageView {...props} tinted /> });
const imageElement = component("kit.image", { draw: (props) => <ImageView {...props} tinted={false} /> });

function withPath(create: () => Element, name: string) {
  return (path: unknown) => {
    if (typeof path !== "string" || !path) throw new TypeError(`${name}(path) expects a path string`);
    const element = create();
    element.node.props.path = path;
    return element;
  };
}

const div = () => new Element(blank("div"));
const styled = (...names: string[]) => () => {
  const element = div() as Element & Record<string, () => Element>;
  for (const name of names) element[name]!();
  return element;
};
// 构造器引用的样式方法缺失时尽早报错。
for (const name of ["flex", "flex_row", "flex_col", "items_center"])
  if (!(name in NULLARY_STYLES)) throw new Error(`style table is missing ${name}`);

const h_flex = styled("flex", "flex_row", "items_center");
const v_flex = styled("flex", "flex_col");

provide("gpui-kit", { div, svg: withPath(svgElement, "svg"), image: withPath(imageElement, "image") });
provide("gpui-base", { h_flex, v_flex });
