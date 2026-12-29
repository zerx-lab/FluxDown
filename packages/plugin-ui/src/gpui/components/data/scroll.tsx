// `Scroll` / `Scrollbar` / `ScrollbarHandle`（component）与按名字配对的 `Scrollbar`（base）。
import { type Accessor, computed, Scroll, type ScrollRef, signal, untracked, View, type ViewRef, type ViewStyle } from "nsh";
import { Scrollbar as Bar } from "nsh/base";
import type { Element } from "../../element";
import { Kids } from "../../render/draw";
import { report } from "../../scope";
import type { Style } from "../../style";
import { component, type DrawProps, elementId, type Method, provide } from "../registry";
import { bool, refused, Retained, stateOf, UNDECLARED } from "./common";
import { namedScroll } from "./scroll_registry";

type Axis = "vertical" | "horizontal" | "both";

export class ScrollbarHandle extends Retained {
  private static next = 0;
  readonly id = ++ScrollbarHandle.next;
  readonly y = signal<ViewRef | undefined>(undefined);
  readonly x = signal<ViewRef | undefined>(undefined);
  /** 滚到的位置：gpui 的偏移存在句柄里，视图卸载重建后从这里开始。 */
  readonly offset = { x: 0, y: 0 };
  constructor() {
    super("ScrollbarHandle");
  }
}

const handleOf = (value: unknown, api: string) => stateOf(value, ScrollbarHandle, api, "ScrollbarHandle");

/** 滚动容器里这些样式属于内容而不是视口。 */
const CONTENT_KEYS: Readonly<Record<string, true>> = {
  display: true, flexDirection: true, flexWrap: true, alignItems: true, justifyContent: true,
  rowGap: true, columnGap: true, paddingTop: true, paddingRight: true, paddingBottom: true, paddingLeft: true,
};

function split(style: ViewStyle, horizontal: boolean): { outer: ViewStyle; content: ViewStyle } {
  const outer: Style = { flexGrow: 1, flexShrink: 1, minWidth: 0, minHeight: 0 };
  const content: Style = { flexDirection: horizontal ? "row" : "column" };
  for (const [key, value] of Object.entries(style)) (CONTENT_KEYS[key] ? content : outer)[key] = value;
  return { outer: outer as ViewStyle, content: content as ViewStyle };
}

function ScrollView(props: DrawProps) {
  const axis = () => (props.node().props.scroll_axis as Axis | undefined) ?? "vertical";
  const handle = () => props.node().props.handle as ScrollbarHandle;
  const parts = computed(() => split(props.frame.style, axis() === "horizontal"));
  const kids = () => <Kids of={() => props.node().kids} ink={props.ink} />;
  // `contentOffset` 一变就会重新定位：起点只在挂载时取一次，且对象恒定。
  const [first, inner] = untracked(() => {
    const { x, y } = handle().offset;
    return [axis() === "horizontal" ? { x } : { y }, { x }] as const;
  });
  const keep = (along: "x" | "y") => (e: { offset: { x: number; y: number } }) => {
    handle().offset[along] = e.offset[along];
  };
  return (
    <Scroll
      {...(props.frame.events as object)}
      testID={props.frame.testID}
      horizontal={axis() === "horizontal"}
      scrollbar={false}
      ref={(ref: ScrollRef) => (axis() === "horizontal" ? handle().x : handle().y).set(ref)}
      contentOffset={first}
      onScroll={keep(axis() === "horizontal" ? "x" : "y")}
      style={parts().outer}
      contentStyle={parts().content}
    >
      <If when={axis() === "both"} else={kids()}>
        {/* NSH 的滚动视图只有一个轴：双轴时纵向里嵌横向。 */}
        <Scroll horizontal scrollbar={false} ref={(ref: ScrollRef) => handle().x.set(ref)} contentOffset={inner} onScroll={keep("x")}>
          {kids()}
        </Scroll>
      </If>
    </Scroll>
  );
}

/** 铺满父元素的条：纵向贴右边，横向贴下边；中间区域不拦截指针。 */
function Bars(props: { axis: Accessor<Axis>; mode: Accessor<string | undefined>; y: Accessor<ViewRef | undefined>; x: Accessor<ViewRef | undefined> }) {
  const bar = (axis: "vertical" | "horizontal", target: Accessor<ViewRef | undefined>) => (
    <Bar
      scroll={target()}
      axis={axis}
      mode={(props.mode() ?? "scrolling") as "scrolling" | "hover" | "always"}
      // gpui 主题的滚动条:16 宽的轨道里离边 4 放 6 宽的滑块。
      thumbClass="rounded-full bg-muted-foreground/60 hover:bg-muted-foreground/80"
      style={{
        position: "absolute",
        right: 0,
        bottom: 0,
        ...(axis === "vertical" ? { top: 0, width: 16, paddingLeft: 6, paddingRight: 4, paddingVertical: 4 } : { left: 0, height: 16, paddingTop: 6, paddingBottom: 4, paddingHorizontal: 4 }),
      }}
    />
  );
  return (
    <>
      <If when={props.axis() !== "horizontal"}>{bar("vertical", props.y)}</If>
      <If when={props.axis() !== "vertical"}>{bar("horizontal", props.x)}</If>
    </>
  );
}

function ComponentScrollbar(props: DrawProps) {
  const node = () => props.node();
  if (Object.keys(node().style).length)
    report("Scrollbar", new Error("Scrollbar is a low-level Element and does not support shell style"));
  const handle = () => node().props.handle as ScrollbarHandle;
  return (
    <View testID={props.frame.testID} style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0, pointerEvents: "box-none" }}>
      <Bars
        axis={() => (node().props.scroll_axis as Axis | undefined) ?? "vertical"}
        mode={() => node().props.mode as string | undefined}
        y={() => handle().y()}
        x={() => handle().x()}
      />
    </View>
  );
}

function BaseScrollbar(props: DrawProps) {
  const node = () => props.node();
  const target = () => namedScroll(node().props.target as string)();
  return (
    <View testID={props.frame.testID} style={{ alignSelf: "stretch", flexGrow: 1, pointerEvents: "box-none", ...props.frame.style }}>
      <Bars
        axis={() => (node().props.axis as Axis | undefined) ?? (node().props.default_axis as Axis)}
        mode={() => node().props.mode as string | undefined}
        y={target}
        x={target}
      />
    </View>
  );
}

const scrollAxis: Method = function (this: Element, axis: unknown) {
  if (axis !== "vertical" && axis !== "horizontal" && axis !== "both")
    throw new TypeError("axis expects vertical, horizontal, or both");
  this.node.props.scroll_axis = axis;
  return this;
} as Method;

const viewport: Method = function (this: Element, value: unknown) {
  bool(value, "Scrollbar.viewport_from_layout");
  return this;
} as Method;

const scroll = component("component.Scroll", {
  draw: ScrollView,
  methods: { ...refused("Scroll", UNDECLARED), scroll_axis: scrollAxis },
});

const scrollbar = component("component.Scrollbar", {
  draw: ComponentScrollbar,
  methods: {
    ...refused("Scrollbar", UNDECLARED),
    scroll_axis: scrollAxis,
    viewport_from_layout: viewport,
    child: (() => {
      throw new TypeError("Scrollbar does not accept children");
    }) as Method,
  },
});

const base = component("base.Scrollbar", { draw: BaseScrollbar });

function named(axis: Axis) {
  return (id: unknown) => {
    const name = elementId(id);
    const element = base(`scrollbar:${name}:${axis}`);
    element.node.props.target = name;
    element.node.props.default_axis = axis;
    return element;
  };
}

provide("gpui-component", {
  ScrollbarHandle: { new: () => new ScrollbarHandle() },
  Scroll: {
    new: (handle: unknown) => {
      const state = handleOf(handle, "Scroll.new(handle)");
      const element = scroll(`scroll:${state.id}`);
      element.node.props.handle = state;
      return element;
    },
  },
  Scrollbar: {
    new: (id: unknown, handle: unknown) => {
      const element = scrollbar(elementId(id));
      element.node.props.handle = handleOf(handle, "Scrollbar.new(id, handle)");
      return element;
    },
  },
});
provide("gpui-base", {
  Scrollbar: {
    new: named("both"),
    horizontal: named("horizontal"),
    vertical: named("vertical"),
  },
});
