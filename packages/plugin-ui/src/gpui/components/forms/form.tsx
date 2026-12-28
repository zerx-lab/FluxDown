// `Form` / `VForm` / `HForm` / `Field`：字段网格；方向、标签宽度与尺寸由表单下发给字段。
import { context, Text, View, type ViewStyle } from "nsh";
import { Kids } from "../../render/draw";
import { textStyle } from "../../render/text";
import { colors } from "../../theme";
import { component, type DrawProps, type Method, provide } from "../registry";
import { boolean, integer, onlyChildren, prop, refuse, sizeMethod, sizeOf, string, textProp } from "./common";

interface Layout {
  horizontal: boolean;
  labelWidth: number;
  size: string;
}
const FormLayout = context<() => Layout>(() => ({ horizontal: false, labelWidth: 140, size: "medium" }));

const GAP = { xsmall: 6, small: 6, medium: 8, large: 12 } as const;
const ALIGN = { start: "flex-start", center: "center", end: "flex-end" } as const;

function FormView(props: DrawProps & { horizontal: boolean }) {
  const gap = () => GAP[sizeOf(props.node())];
  const layout = (): Layout => ({
    horizontal: props.horizontal,
    labelWidth: (props.node().props.label_width as number | undefined) ?? 140,
    size: sizeOf(props.node()),
  });
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      style={{
        display: "grid",
        gridTemplateColumns: `repeat(${(props.node().props.columns as number | undefined) ?? 1}, minmax(0, 1fr))`,
        columnGap: gap() * 3,
        rowGap: gap(),
        width: "100%",
        minWidth: 0,
        flexShrink: 1,
        ...props.frame.style,
      }}
    >
      <FormLayout.Provider value={layout}>
        <Kids of={() => props.node().kids.filter((field) => field.props.visible !== false)} ink={props.ink} />
      </FormLayout.Provider>
    </View>
  );
}

function FieldView(props: DrawProps) {
  const layout = FormLayout();
  const node = () => props.node();
  const label = () => textProp(node(), "label");
  const description = () => textProp(node(), "description");
  const indented = () => label() !== undefined || (layout().horizontal && node().props.label_indent !== false);
  const labelBox = (): ViewStyle => (layout().horizontal ? { width: layout().labelWidth, flexShrink: 0 } : {});
  // gpui-component `Field` 的间距：横排 `gap`，竖排及外层 `gap / 2`。
  const space = () => (layout().size === "large" ? 8 : 4);
  const inner = () => (layout().horizontal ? space() : space() / 2);
  const align = () => node().props.align as keyof typeof ALIGN | undefined;
  return (
    <View
      testID={props.frame.testID}
      style={{
        display: node().props.visible === false ? "none" : "flex",
        flexDirection: "column",
        rowGap: space() / 2,
        minWidth: 0,
        gridColumn: node().props.col_span === undefined ? undefined : `span ${node().props.col_span as number}`,
        ...props.frame.style,
      }}
    >
      <View
        style={{
          flexDirection: layout().horizontal ? "row" : "column",
          columnGap: inner(),
          rowGap: inner(),
          alignItems: align() ? ALIGN[align()!] : "stretch",
        }}
      >
        <If when={indented()}>
          <View style={{ flexDirection: "row", columnGap: 4, alignItems: "center", ...labelBox() }}>
            <If when={label() !== undefined}>
              <Text style={textStyle({ ...props.ink(), color: colors().foreground, fontSize: 14, fontWeight: 500, flexShrink: 1 }) as ViewStyle}>
                {label()}
              </Text>
              <If when={node().props.required === true}>
                <Text accessibilityLabel="required" style={textStyle({ color: colors().destructive, fontSize: 14, fontWeight: 500 }) as ViewStyle}>
                  *
                </Text>
              </If>
            </If>
          </View>
        </If>
        <View style={{ flexDirection: "column", flexGrow: layout().horizontal ? 1 : 0, flexShrink: 1, minWidth: 0, alignSelf: align() && !layout().horizontal ? ALIGN[align()!] : undefined }}>
          <Kids of={() => node().kids} ink={props.ink} />
        </View>
      </View>
      {/* gpui-component 总是渲染说明行,空行也占一个行间距。 */}
      <View style={{ flexDirection: "row", columnGap: inner() }}>
        <If when={layout().horizontal && indented()}>
          <View style={labelBox()} />
        </If>
        <If when={description() !== undefined}>
          <Text style={textStyle({ ...props.ink(), color: colors().muted_foreground, fontSize: 12, flexShrink: 1 }) as ViewStyle}>
            {description()}
          </Text>
        </If>
      </View>
    </View>
  );
}

const field = component("component.Field", {
  draw: FieldView,
  methods: {
    label: prop("label", "Field.label(label)", string),
    description: prop("description", "Field.description(description)", string),
    required: prop("required", "Field.required", boolean),
    visible: prop("visible", "Field.visible", boolean),
    label_indent: prop("label_indent", "Field.label_indent", boolean),
    align: prop("align", "Field.align(align)", (value) => {
      if (value !== "start" && value !== "center" && value !== "end") throw new TypeError(`unsupported Field alignment \`${String(value)}\``);
      return value;
    }),
    col_span: prop("col_span", "Field.col_span", integer),
    ...refuse("disabled", "selected", "on_click"),
  },
});

const formMethods: Record<string, Method> = {
  columns: prop("columns", "Form.columns", integer),
  label_width: prop("label_width", "Form.label_width(width)", (value, api) => {
    if (typeof value !== "number" || !Number.isFinite(value) || value < 0) throw new TypeError(`${api} expects a nonnegative finite number`);
    return value;
  }),
  size: sizeMethod,
  ...onlyChildren("Form", "component.Field"),
  ...refuse("disabled", "selected", "on_click"),
};
const vertical = component("component.VForm", { draw: (props) => <FormView {...props} horizontal={false} />, methods: formMethods });
const horizontal = component("component.HForm", { draw: (props) => <FormView {...props} horizontal />, methods: formMethods });
const plain = component("component.Form", { draw: (props) => <FormView {...props} horizontal={false} />, methods: formMethods });

provide("gpui-component", {
  Field: { new: () => field() },
  Form: { new: () => plain() },
  VForm: { new: () => vertical() },
  HForm: { new: () => horizontal() },
});
