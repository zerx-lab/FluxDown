// `h_resizable` / `v_resizable` / `resizable_panel`（base）与 `Resizable` / `ResizablePanel`（component）：
// 拖动、键盘与尺寸保持都由 nsh/base 的 ResizablePanelGroup 承担。
import { computed, View, type ViewStyle } from "nsh";
import { ResizablePanel, ResizablePanelGroup } from "nsh/base";
import type { Element, Node } from "../../element";
import { Draw, Kids } from "../../render/draw";
import { call } from "../../render/events";
import { report } from "../../scope";
import { colors } from "../../theme";
import { component, type DrawProps, elementId, type Method, provide } from "../registry";
import { num, refused, typedChild, UNDECLARED } from "./common";

const GROUPS: Record<string, true> = { "base.resizable": true, "component.Resizable": true };
const PANELS: Record<string, true> = { "base.resizable_panel": true, "component.ResizablePanel": true };

function PanelView(props: DrawProps) {
  const node = () => props.node();
  const parent = node().parent;
  if (!parent || !GROUPS[parent.kind]) {
    report("resizable_panel", new Error("a resizable_panel() belongs to an h_resizable() or v_resizable(): its size and its drag handle are the group's"));
  }
  const range = () => node().props.size_range as [number, number | null] | undefined;
  return (
    <ResizablePanel
      {...(props.frame.events as object)}
      testID={props.frame.testID}
      size={(node().props.panel_size as number | undefined) ?? null}
      minSize={range()?.[0] ?? 100}
      maxSize={range()?.[1] ?? null}
      visible={node().props.visible !== false}
      style={{ overflow: "hidden", ...props.frame.style }}
    >
      <Kids of={() => node().kids} ink={props.ink} />
    </ResizablePanel>
  );
}

function GroupView(props: DrawProps) {
  const node = () => props.node();
  const vertical = () => node().props.axis === "vertical";
  const panels = computed(() => node().kids.map((kid, index) => ({ key: `${kid.key ?? kid.kind}:${index}`, kid })));
  const box = (): ViewStyle => {
    const cross = node().props.cross_size as number | undefined;
    return {
      // 组本身填满外框(`size_full`);外框没有尺寸时与 gpui 一样看不见。
      width: "100%",
      height: "100%",
      flexShrink: 1,
      minWidth: 0,
      minHeight: 0,
      ...(cross === undefined ? null : vertical() ? { width: cross } : { height: cross }),
      ...props.frame.style,
    };
  };
  return (
    <View testID={props.frame.testID} {...(props.frame.events as object)} style={box()}>
      <ResizablePanelGroup
        axis={vertical() ? "vertical" : "horizontal"}
        handleStyle={{ backgroundColor: colors().border }}
        handleAccessibilityLabel="Resize"
        onResize={(event: { sizes: number[] }) => {
          const handler = node().on.on_resize;
          if (handler) call(node(), "on_resize", handler, event.sizes);
        }}
      >
        <Each of={panels()} key={(entry) => entry.key}>
          {(entry) => (
            <If when={PANELS[entry().kid.kind]} else={<ResizablePanel><Draw node={() => entry().kid} ink={props.ink} /></ResizablePanel>}>
              <Draw node={() => entry().kid} ink={props.ink} />
            </If>
          )}
        </Each>
      </ResizablePanelGroup>
    </View>
  );
}

const positive = (value: unknown, api: string) => num(value, `${api} expects a positive finite pixel value`, Number.MIN_VALUE);

const panelSize = (api: string): Method =>
  function (this: Element, value: unknown) {
    this.node.props.panel_size = api === "resizable_panel size" ? num(value, `${api} must be a finite non-negative number`, 0) : positive(value, api);
    return this;
  } as Method;

const sizeRange = (strict: boolean): Method =>
  function (this: Element, min: unknown, max?: unknown) {
    if (strict && max === undefined) throw new TypeError("ResizablePanel.size_range expects two numbers");
    const low = num(min, "size_range min must be a finite non-negative number", 0);
    const high = max === undefined || max === null ? null : num(max, "size_range max must be a finite non-negative number", 0);
    if (high !== null && high < low) throw new RangeError("size_range maximum must be greater than or equal to its minimum");
    this.node.props.size_range = [low, high];
    return this;
  } as Method;

const visible: Method = function (this: Element, value: unknown) {
  this.node.props.visible = Boolean(value);
  return this;
} as Method;

const crossSize: Method = function (this: Element, value: unknown) {
  this.node.props.cross_size = positive(value, "Resizable.cross_size");
  return this;
} as Method;

/** gpui-component 的 `Resizable` 不实现 Styled：样式写在外层或面板上。 */
const unstyled: Record<string, Method> = Object.fromEntries(
  ["w", "h", "size", "flex_1", "bg", "p", "m", "border", "w_full", "h_full", "size_full"].map((name) => [
    name,
    (() => {
      throw new TypeError("Resizable does not implement Styled; style its parent or panels");
    }) as Method,
  ]),
);

const baseGroup = component("base.resizable", { draw: GroupView });
const basePanel = component("base.resizable_panel", {
  draw: PanelView,
  methods: { size: panelSize("resizable_panel size"), size_range: sizeRange(false), visible },
});
const group = component("component.Resizable", {
  draw: GroupView,
  methods: {
    ...refused("Resizable", UNDECLARED),
    ...unstyled,
    cross_size: crossSize,
    child: typedChild("Resizable", ["ResizablePanel"]),
  },
});
const panel = component("component.ResizablePanel", {
  draw: PanelView,
  methods: { ...refused("ResizablePanel", UNDECLARED), size: panelSize("ResizablePanel.size"), size_range: sizeRange(true), visible },
});

const oriented = (axis: "horizontal" | "vertical") => (id: unknown) => {
  const element = baseGroup(elementId(id));
  element.node.props.axis = axis;
  return element;
};

provide("gpui-base", {
  h_resizable: oriented("horizontal"),
  v_resizable: oriented("vertical"),
  resizable_panel: () => basePanel(),
});
provide("gpui-component", {
  Resizable: { new: (id: unknown) => group(elementId(id)) },
  ResizablePanel: { new: () => panel() },
});
