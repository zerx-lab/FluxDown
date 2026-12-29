// 记录树 → NSH。按 `kind:id|序号` 做键，重绘时同一位置的组件实例与原生状态保留。
import { type Accessor, computed, effect, cleanup, signal, Scroll, type ScrollRef, Text, untracked, View, type ViewStyle } from "nsh";
import { attachNamedScroll } from "../components/data/scroll_registry";
import { drawOf, type DrawProps } from "../components/registry";
import type { Node } from "../element";
import { Entity } from "../handles";
import type { Style } from "../style";
import type { ViewEntity } from "../view";
import { ActiveDescendant, createFrame, Groups } from "./frame";
import { splitStyle, textStyle } from "./text";
import { ViewRoot } from "./view_root";

interface Keyed {
  key: string;
  node: Node;
}

const entityIds = new WeakMap<object, number>();
let nextEntity = 0;
function entityId(entity: object): number {
  let id = entityIds.get(entity);
  if (id === undefined) entityIds.set(entity, (id = ++nextEntity));
  return id;
}

function keyed(nodes: readonly Node[]): Keyed[] {
  const used = new Set<string>();
  return nodes.map((node, i) => {
    const entity = node.props.entity;
    let key = entity instanceof Entity ? `#view:${entityId(entity)}` : `${node.kind}:${node.key ?? i}`;
    if (used.has(key)) key += `#${i}`;
    used.add(key);
    return { key, node };
  });
}

/** 渲染一组节点。 */
export function Kids(props: { of: Accessor<readonly Node[]>; ink: Accessor<Style> }) {
  const list = computed(() => keyed(props.of()));
  return (
    <Each of={list()} key={(e: Keyed) => e.key}>
      {(entry: Accessor<Keyed>) => <Draw node={() => entry().node} ink={props.ink} />}
    </Each>
  );
}

/** 插槽里的元素（`content`、`trigger` …）。 */
export function Slot(props: { node: Accessor<Node>; name: string; ink: Accessor<Style> }) {
  return <Kids of={() => props.node().slots[props.name] ?? []} ink={props.ink} />;
}

export function Draw(props: { node: Accessor<Node>; ink: Accessor<Style> }) {
  // 键里带 kind，同一实例内不变。
  const kind = untracked(() => props.node().kind);
  if (kind === "#text") return <Text style={textStyle(props.ink()) as ViewStyle}>{props.node().props.text as string}</Text>;
  if (kind === "#view") return <ViewRoot entity={untracked(() => props.node().props.entity as ViewEntity)} ink={props.ink} host={props.node} />;

  const { frame, hovered, active } = createFrame(props.node);
  const groups = Groups();
  const ink = computed(() => {
    const node = props.node();
    const out: Style = { ...props.ink(), ...splitStyle(node.style).text };
    if (node.hover && hovered()) Object.assign(out, splitStyle(node.hover).text);
    for (const entry of node.groupHover ?? []) if (groups.get(entry.group)?.()) Object.assign(out, splitStyle(entry.style).text);
    return out;
  });
  const Component = drawOf(kind) ?? Box;
  const group = untracked(() => props.node().props.group as string | undefined);
  const content = () => {
    if (group === undefined) return <Component node={props.node} ink={ink} frame={frame} />;
    return (
      <Groups.Provider value={new Map([...groups, [group, hovered]])}>
        <Component node={props.node} ink={ink} frame={frame} />
      </Groups.Provider>
    );
  };
  if (!active) return content();
  return <ActiveDescendant.Provider value={active}>{content()}</ActiveDescendant.Provider>;
}

/** 滚动容器里这些样式属于内容而不是视口。 */
const CONTENT_KEYS: Readonly<Record<string, true>> = {
  display: true, flexDirection: true, flexWrap: true, alignItems: true, justifyContent: true, alignContent: true,
  rowGap: true, columnGap: true, paddingTop: true, paddingRight: true, paddingBottom: true, paddingLeft: true,
  gridTemplateColumns: true, gridTemplateRows: true,
};

function splitScroll(style: ViewStyle): { outer: ViewStyle; content: ViewStyle } {
  const outer: Style = {};
  const content: Style = {};
  for (const [key, value] of Object.entries(style)) (CONTENT_KEYS[key] ? content : outer)[key] = value;
  return { outer: outer as ViewStyle, content: content as ViewStyle };
}

/** `frames(list, interval)`：按间隔轮换一段文字。 */
function Frames(props: { list: readonly string[]; interval: number; ink: Accessor<Style> }) {
  const at = signal(0);
  effect(() => {
    const id = setInterval(() => at.update((v) => (v + 1) % props.list.length), props.interval);
    cleanup(() => clearInterval(id));
  });
  return <Text style={textStyle(props.ink()) as ViewStyle}>{props.list[at()] ?? ""}</Text>;
}

/** `div` / `h_flex` / `v_flex`：普通容器，设置了滚动时换成 Scroll。 */
export function Box(props: DrawProps) {
  const axis = computed(() => {
    const style = props.node().style;
    return style.overflowY === "scroll" ? "y" : style.overflowX === "scroll" ? "x" : null;
  });
  const frames = computed(() => (props.node().props.motion as { kind: string; list?: string[]; interval?: number }[] | undefined)?.find((m) => m.kind === "frames"));
  const content = () => (
    <>
      <If when={frames()}>{(m) => <Frames list={m().list!} interval={m().interval!} ink={props.ink} />}</If>
      <Kids of={() => props.node().kids} ink={props.ink} />
    </>
  );
  // `overflow_*_scrollbar` 原生外面套一层 `size_full` 的盒子，内容至少占满它（scroll/scrollable.rs）。
  const bars = () => props.node().props.scrollbar === true;
  return (
    <If
      when={axis()}
      else={
        <View
          {...props.frame.events}
          testID={props.frame.testID}
          tooltip={props.frame.tooltip}
          // gpui 没设颜色的边框是透明的。
          style={{ flexShrink: 1, borderColor: "#00000000", ...props.frame.style }}
          hoverStyle={props.frame.hoverStyle}
          activeStyle={props.frame.activeStyle}
          focusStyle={props.frame.focusStyle}
        >
          {content()}
        </View>
      }
    >
      <Scroll
        {...props.frame.events}
        testID={props.frame.testID}
        horizontal={axis() === "x"}
        scrollbar={bars()}
        ref={(ref: ScrollRef) => attachNamedScroll(props.node().key, ref)}
        style={{ flexShrink: 1, minHeight: 0, minWidth: 0, borderColor: "#00000000", ...(bars() ? { width: "100%", height: "100%" } : null), ...splitScroll(props.frame.style).outer }}
        contentStyle={{ ...(bars() ? (axis() === "x" ? { minWidth: "100%" } : { minHeight: "100%" }) : null), ...splitScroll(props.frame.style).content }}
      >
        {content()}
      </Scroll>
    </If>
  );
}
