// `DescriptionList` / `DescriptionItem`。条目是带类型的数据，由列表按列数分行后绘制。
import { computed, Text, View } from "nsh";
import { Element, type Node, unwrap } from "../../element";
import { withAlpha } from "../../../ui";
import { colors, theme } from "../../theme";
import { component, type DrawProps, provide } from "../registry";
import { bool, integer, noChildren, set, sizeMethod, type Size, str } from "./args";
import { label, radius } from "./look";

const ITEM = "component.DescriptionItem";
const LABEL_WIDTH = 120;
const PADDING: Record<Size, readonly [x: number, y: number, gap: number]> = {
  xsmall: [4, 2, 2],
  small: [4, 2, 2],
  medium: [8, 4, 4],
  large: [12, 6, 8],
};

interface Cell {
  label: string;
  value: string;
  span: number;
}

/** 按列数装行；超过整行的跨度收窄到一整行。 */
function pack(items: readonly Node[], columns: number): Cell[][] {
  const rows: Cell[][] = [];
  let used = 0;
  for (const item of items) {
    const span = Math.min((item.props.span as number | undefined) ?? 1, columns);
    if (rows.length === 0 || used + span > columns) {
      rows.push([]);
      used = 0;
    }
    rows[rows.length - 1]!.push({ label: item.props.label as string, value: (item.props.value as string | undefined) ?? "", span });
    used += span;
  }
  return rows;
}

function ListView(props: DrawProps) {
  const p = () => props.node().props;
  const vertical = () => p().vertical === true;
  const bordered = () => p().bordered !== false;
  const columns = () => (p().columns as number | undefined) ?? 3;
  const metrics = () => PADDING[(p().size as Size | undefined) ?? "medium"];
  const rows = computed(() => pack(props.node().kids, columns()));
  // 与 gpui 一致：标签是 `text_sm`，值继承正文字号。
  const text = computed(() => label({ ...props.ink() }));
  const labelText = computed(() => label({ ...props.ink(), fontSize: 14, color: colors().foreground }));
  const padding = () => ({
    paddingLeft: bordered() ? metrics()[0] : 0,
    paddingRight: bordered() ? metrics()[0] : 0,
    paddingTop: bordered() ? metrics()[1] : 0,
    paddingBottom: bordered() ? metrics()[1] : 0,
  });
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{ flexDirection: "column", minWidth: 0, ...props.frame.style }}
    >
      <View
        role="list"
        style={{
          flexDirection: "column",
          overflow: "hidden",
          rowGap: bordered() ? 0 : metrics()[2],
          borderRadius: bordered() ? radius().md : 0,
          borderWidth: bordered() ? 1 : 0,
          borderColor: colors().border,
        }}
      >
        <Each of={rows()}>
          {(row, index) => (
            <View
              style={{
                flexDirection: "row",
                alignItems: "center",
                borderBottomWidth: bordered() && index() < rows().length - 1 ? 1 : 0,
                borderColor: colors().border,
              }}
            >
              <Each of={row()}>
                {(cell, at) => (
                  <View
                    role="group"
                    accessibilityLabel={`${cell().label}: ${cell().value}`}
                    style={{
                      flexDirection: vertical() ? "column" : "row",
                      alignItems: vertical() ? "stretch" : "flex-start",
                      flexGrow: 1,
                      flexShrink: 1,
                      flexBasis: `${(cell().span / columns()) * 100}%`,
                      minWidth: 0,
                      overflow: "hidden",
                    }}
                  >
                    <View
                      style={{
                        ...padding(),
                        width: vertical() ? undefined : LABEL_WIDTH,
                        flexShrink: 0,
                        borderColor: colors().border,
                        borderRightWidth: bordered() && !vertical() ? 1 : 0,
                        borderLeftWidth: bordered() && !vertical() && at() > 0 ? 1 : 0,
                        borderBottomWidth: bordered() && vertical() ? 1 : 0,
                        // `description_list_label`：背景叠一层淡边框色。
                        backgroundColor: bordered() ? withAlpha(colors().border, theme().is_dark ? 0.5 : 0.2) : "#00000000",
                      }}
                    >
                      <Text style={labelText()}>{cell().label}</Text>
                    </View>
                    <View style={{ ...padding(), flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
                      <Text style={text()}>{cell().value}</Text>
                    </View>
                  </View>
                )}
              </Each>
            </View>
          )}
        </Each>
      </View>
    </View>
  );
}

const list = component("component.DescriptionList", {
  draw: ListView,
  methods: {
    vertical: function (this: Element) {
      this.node.props.vertical = true;
      return this;
    },
    bordered: set("bordered", (v) => bool(v, "DescriptionList.bordered expects a boolean")),
    columns: set("columns", (v) => integer(v, "DescriptionList.columns expects an integer from 1 through 10", 1, 10)),
    size: sizeMethod("DescriptionList"),
    child: function (this: Element, value: unknown) {
      const item = unwrap(value);
      if (item?.kind !== ITEM) throw new Error("DescriptionList accepts only DescriptionItem children");
      if (Object.keys(item.style).length > 0)
        throw new Error("DescriptionItem does not accept style methods because its native value is a typed, non-element list part");
      return Element.prototype.child.call(this, value);
    },
  },
});
const item = component(ITEM, {
  draw: () => <View />,
  methods: {
    value: set("value", (v) => str(v, "DescriptionItem.value(value) expects a string")),
    span: set("span", (v) => integer(v, "DescriptionItem.span expects a positive integer", 1)),
    child: noChildren("DescriptionItem does not accept children; use value(string)"),
  },
});

provide("gpui-component", {
  DescriptionList: { new: () => list() },
  DescriptionItem: {
    new: (name: unknown) => {
      const element = item();
      element.node.props.label = str(name, "DescriptionItem(label) expects a string");
      return element;
    },
  },
});
