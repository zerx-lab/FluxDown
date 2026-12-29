// 虚拟列表：`list` / `uniform_list` / `v_virtual_list` / `h_virtual_list`，只物化可见行。
import { type Accessor, cleanup, computed, effect, List, type ListRef, signal, untracked, View, type ViewRef, type ViewStyle } from "nsh";
import { callContext } from "../context";
import { blank, type Element, inLayout, inPass, type Node, rootNode } from "../element";
import { VirtualListScrollHandle } from "../handles";
import { Kids } from "../render/draw";
import { bubble, type Bounds, call, ownerOf, type Point, pointer, signatureOf } from "../render/events";
import { report } from "../scope";
import type { Style } from "../style";
import { attachNamedScroll } from "./data/scroll_registry";
import { component, type DrawProps, provide } from "./registry";

type GetKey = (index: number) => unknown;
type Render = (arg: unknown, cx: unknown) => unknown;

interface ListData {
  count: number;
  sizes: number | readonly number[] | null;
  get_key: GetKey;
  render: Render;
  /** `list` 按单项调用，其余按区间调用。 */
  perItem: boolean;
}

const RANGE_HINT = "once per visible range, with { start, end }";

function check(shape: string, id: unknown, count: unknown, get_key: unknown, render: unknown, hint: string): string {
  if (typeof id !== "string" && typeof id !== "number") throw new TypeError(`${shape} expects a string id`);
  if (!Number.isInteger(count) || (count as number) < 0) throw new TypeError(`${shape} expects a whole, non-negative item_count`);
  if (typeof get_key !== "function") throw new TypeError(`${shape} expects get_key to be a function of the index`);
  if (typeof render !== "function") throw new TypeError(`${shape} expects render to be a function, called ${hint}`);
  return String(id);
}

const keyOf = (list: Node, index: number): string => inLayout(list, () => String((list.props.list as ListData).get_key(index)));

/** 右击载荷里随参照元素变化的部分，其余字段原样转交。 */
interface Press {
  position: Point;
  local_position: Point;
  bounds: Bounds;
}

function Row(props: { list: Accessor<Node>; index: Accessor<number>; ink: Accessor<Style>; horizontal: boolean }) {
  const data = () => props.list().props.list as ListData;
  let view: ViewRef | undefined;
  let measured: { width: number; height: number } | undefined;
  /** 本行自己上报的右击载荷：坐标已相对行盒。 */
  let pressed: object | undefined;
  // 整个列表一个处理器，按行的稳定键回报：`on_item_click(key, cx)`、`on_item_secondary_click(key, event, cx)`。
  // 源码在行外包一层带这两个回调的元素：这个节点接在行根与列表之间，行内事件冒泡到列表前经过它。
  const wrapper = computed((): Node => {
    const list = props.list();
    const node = blank("div");
    node.parent = list;
    const { on_item_click: click, on_item_secondary_click: secondary } = list.on;
    if (click) node.on.on_click = () => call(list, "on_item_click", click, keyOf(list, props.index()));
    if (secondary)
      node.on["on_mouse_down:right"] = (event: Press) => {
        const key = keyOf(list, props.index());
        const send = (payload: Press) => call(list, "on_item_secondary_click", secondary, key, payload);
        if (event === pressed) return void send(event);
        // 行内元素上报的坐标相对那个元素：换成相对行盒。
        void view?.measure().then((at) => {
          if (!at) return;
          const { x, y } = at.pagePosition;
          send({
            ...event,
            local_position: { x: event.position.x - x, y: event.position.y - y },
            bounds: { x, y, ...at.bounds.size },
          });
        });
      };
    return node;
  });
  const nodes = computed((): Node[] => {
    const list = props.list();
    const { count, render, perItem } = data();
    const index = props.index();
    if (index >= count) return [];
    try {
      return inLayout(list, () =>
        inPass(() => {
          const cx = callContext(ownerOf(list));
          const produced = perItem ? render(index, cx) : (render({ start: index, end: index + 1 }, cx) as unknown[])?.[0];
          if (produced === undefined || produced === null) throw new Error("the item renderer returned nothing for a visible row");
          const node = rootNode(produced);
          node.parent = wrapper();
          return [node];
        }),
      );
    } catch (error) {
      report("list item renderer", error);
      return [];
    }
  });
  const size = (): ViewStyle | undefined => {
    const { sizes } = data();
    if (sizes === null) return undefined;
    const extent = typeof sizes === "number" ? sizes : sizes[props.index()];
    return props.horizontal ? { width: extent, height: "100%" } : { height: extent };
  };
  return (
    <View
      style={{ flexDirection: "column", ...size() }}
      ref={(ref: ViewRef) => (view = ref)}
      onLayout={(e: { bounds: { size: { width: number; height: number } } }) => (measured = e.bounds.size)}
      onPress={
        props.list().on.on_item_click
          ? (e: Parameters<typeof pointer>[0] & { clickCount: number }) =>
              bubble(wrapper(), "on_click", { click_count: e.clickCount, ...pointer(e, measured) }, signatureOf(e))
          : undefined
      }
      onContextMenu={
        props.list().on.on_item_secondary_click
          ? (e: Parameters<typeof pointer>[0]) => {
              const event = { button: "right", click_count: 1, ...pointer(e, measured) };
              pressed = event;
              bubble(wrapper(), "on_mouse_down:right", event, signatureOf(e));
            }
          : undefined
      }
    >
      <Kids of={nodes} ink={props.ink} />
    </View>
  );
}

/** 源码里一个可见区间内键重复即报错；NSH 逐行物化，这里在可见区间变化时核对。 */
function checkKeys(list: Node, start: number, end: number): void {
  const unique = new Set<string>();
  for (let index = start; index < end; index++) {
    const key = keyOf(list, index);
    if (unique.has(key)) {
      report("list item renderer", new TypeError(`virtual list get_key returned duplicate key \`${key}\` in one visible range`));
      return;
    }
    unique.add(key);
  }
}

/** 虚拟列表第 `index` 项沿滚动轴的起止：尺寸是脚本给定的。 */
function span({ sizes, count }: ListData, index: number): [number, number] | undefined {
  if (sizes === null || index >= count) return undefined;
  if (typeof sizes === "number") return [index * sizes, (index + 1) * sizes];
  let start = 0;
  for (let i = 0; i < index; i++) start += sizes[i]!;
  return [start, start + sizes[index]!];
}

type Layout = { bounds: { size: { width: number; height: number } } };

function ListView(props: DrawProps & { horizontal: boolean }) {
  const node = () => props.node();
  const data = () => node().props.list as ListData;
  const source = computed(() => {
    const { count } = data();
    return { length: count, at: (index: number) => index };
  });
  // `track_scroll` 只对虚拟列表有效；`list` / `uniform_list` 的位置是按标识自带的，原生同样忽略并告警。
  const handle = computed(() => (data().sizes === null ? undefined : (node().props.track_scroll as VirtualListScrollHandle | undefined)));
  if (untracked(() => data().sizes === null && node().props.track_scroll !== undefined))
    console.warn("gpui: track_scroll is ignored on list and uniform_list: only virtual lists take a VirtualListScrollHandle");
  const view = signal<ListRef | undefined>(undefined);
  effect(() => {
    const ref = view();
    const tracked = handle();
    if (ref && tracked) cleanup(untracked(() => tracked.attach(ref, (index) => span(data(), index), props.horizontal)));
  });
  const estimate = () => {
    const { sizes } = data();
    return sizes === null ? undefined : typeof sizes === "number" ? sizes : sizes[0];
  };
  const events = () => props.frame.events as { ref?: (ref: ListRef) => void; onLayout?: (e: Layout) => void };
  return (
    <List
      {...props.frame.events}
      testID={props.frame.testID}
      each={source()}
      horizontal={props.horizontal}
      estimatedItemSize={estimate()}
      initialScrollAtEnd={node().props.with_follow_mode === "tail"}
      maintainVisibleContentPosition={node().props.with_follow_mode === "tail" ? { autoscrollToBottomThreshold: 0.1 } : undefined}
      keyExtractor={(index: number) => keyOf(node(), index)}
      ref={(ref: ListRef) => {
        events().ref?.(ref);
        view.set(ref);
        attachNamedScroll(node().key, ref);
      }}
      onLayout={(e: Layout) => {
        events().onLayout?.(e);
        handle()?.resized(e.bounds.size.width, e.bounds.size.height);
      }}
      onContentSizeChange={(e: { size: { width: number; height: number } }) => {
        const tracked = handle();
        if (tracked) Object.assign(tracked.metrics, { contentWidth: e.size.width, contentHeight: e.size.height });
      }}
      onScroll={(e: { offset: { x: number; y: number }; contentSize: { width: number; height: number }; size: { width: number; height: number } }) => {
        const tracked = handle();
        if (tracked)
          tracked.metrics = { x: e.offset.x, y: e.offset.y, width: e.size.width, height: e.size.height, contentWidth: e.contentSize.width, contentHeight: e.contentSize.height };
      }}
      onViewableItemsChange={({ viewableItems }: { viewableItems: { index: number }[] }) => {
        if (viewableItems.length === 0) return;
        const start = viewableItems[0]!.index;
        const end = viewableItems[viewableItems.length - 1]!.index + 1;
        if (!data().perItem) checkKeys(node(), start, end);
        const handler = node().on.on_visible_range_change;
        if (handler) call(node(), "on_visible_range_change", handler, { start, end }, data().count);
      }}
      // 虚拟列表要有确定的视口：没有显式尺寸时撑满父容器。
      style={{ flexGrow: 1, flexShrink: 1, minHeight: 0, minWidth: 0, ...props.frame.style }}
    >
      {(_item: Accessor<number>, index: Accessor<number>) => <Row list={props.node} index={index} ink={props.ink} horizontal={props.horizontal} />}
    </List>
  );
}

const vertical = (props: DrawProps) => <ListView {...props} horizontal={false} />;
const list = component("kit.list", { draw: vertical });
const uniform = component("kit.uniform_list", { draw: vertical });
const vVirtual = component("base.v_virtual_list", { draw: vertical });
const hVirtual = component("base.h_virtual_list", { draw: (props) => <ListView {...props} horizontal /> });

function make(create: (key: string) => Element, id: string, data: ListData): Element {
  const element = create(id);
  element.node.props.list = data;
  return element;
}

function lazy(create: (key: string) => Element, name: string, perItem: boolean) {
  return (id: unknown, item_count: unknown, get_key: unknown, render: unknown) => {
    const shape = `${name}(id, item_count, get_key, render)`;
    const key = check(shape, id, item_count, get_key, render, perItem ? "once per item on screen, with the item's index" : RANGE_HINT);
    return make(create, key, { count: item_count as number, sizes: null, get_key: get_key as GetKey, render: render as Render, perItem });
  };
}

function virtual(create: (key: string) => Element, name: string) {
  return (id: unknown, item_count: unknown, item_sizes: unknown, get_key: unknown, render: unknown) => {
    const shape = `${name}(id, item_count, item_sizes, get_key, render)`;
    const key = check(shape, id, item_count, get_key, render, RANGE_HINT);
    const valid = (size: unknown) => typeof size === "number" && Number.isFinite(size) && size >= 0;
    if (Array.isArray(item_sizes) ? item_sizes.length !== item_count || !item_sizes.every(valid) : !valid(item_sizes))
      throw new TypeError(`${shape}: item_sizes must be ${item_count as number} items; pass one number for a uniform extent, or one per item`);
    return make(create, key, {
      count: item_count as number,
      sizes: item_sizes as number | number[],
      get_key: get_key as GetKey,
      render: render as Render,
      perItem: false,
    });
  };
}

const lists = { list: lazy(list, "list", true), uniform_list: lazy(uniform, "uniform_list", false) };
provide("gpui-kit", lists);
provide("gpui-base", {
  v_virtual_list: virtual(vVirtual, "v_virtual_list"),
  h_virtual_list: virtual(hVirtual, "h_virtual_list"),
  VirtualListScrollHandle,
});
