// `MessageScroller` 与它的保留状态：虚拟列表 + 跟随末尾 + 回到最新按钮。
import { type Accessor, computed, Image, List, type ListRef, signal, Text, untracked, View, type ViewStyle } from "nsh";
import { resolveAsset } from "../../assets";
import { callContext } from "../../context";
import { inLayout, inPass, type Node, rootNode, text } from "../../element";
import { Kids } from "../../render/draw";
import { ownerOf } from "../../render/events";
import { phase, report, run } from "../../scope";
import type { Style } from "../../style";
import { colors } from "../../theme";
import { component, type DrawProps, provide } from "../registry";
import { bool, filled, noChildren, set } from "./args";
import { label, radius } from "./look";

const MAX_ROWS = 1_000_000;

interface Range {
  start: number;
  end: number;
}

interface ScrollInfo {
  offset: { y: number };
  contentSize: { height: number };
  size: { height: number };
}

const isIndex = (value: unknown): value is number => Number.isInteger(value) && (value as number) >= 0;

function range(value: unknown, message: string): Range {
  const { start, end } = (value ?? {}) as Partial<Range>;
  if (!isIndex(start) || !isIndex(end)) throw new TypeError(message);
  return { start, end };
}

export class MessageScrollerState {
  /** 每行一个稳定标识，前插时列表保持滚动锚点。 */
  readonly rows = signal<readonly number[]>([]);
  /** `remeasure` 后行内容重新生成。 */
  readonly measured = signal(0);
  readonly following = signal(true);
  readonly overflow = signal(false);
  private nextRow = 0;
  private released = false;
  ref: ListRef | undefined;
  top = { item_ix: 0, offset_in_item: 0 };

  constructor(item_count: unknown) {
    if (!isIndex(item_count) || item_count > MAX_ROWS)
      throw new TypeError(`MessageScrollerState expects an integer item_count from 0 to ${MAX_ROWS}`);
    this.rows.set(this.fresh(item_count));
    this.top.item_ix = item_count;
  }

  private fresh(count: number): number[] {
    return Array.from({ length: count }, () => this.nextRow++);
  }
  private live(api: string): void {
    if (this.released) throw new Error(`MessageScrollerState.${api}: this state was released`);
  }
  private mutate(api: string): void {
    this.live(api);
    const current = phase();
    if (current === "render" || current === "layout")
      throw new TypeError(`MessageScrollerState.${api} is not allowed during the \`${current}\` phase`);
  }
  private checkTotal(total: number, api: string): void {
    if (total > MAX_ROWS)
      throw new TypeError(`MessageScrollerState.${api} would leave ${total} rows; a transcript holds at most ${MAX_ROWS}`);
  }
  private valid(r: Range): boolean {
    return r.start <= r.end && r.end <= this.rows().length;
  }
  private replace(r: Range, count: number, api: string): boolean {
    const rows = this.rows();
    this.checkTotal(rows.length - Math.max(0, Math.min(r.end, rows.length) - r.start) + count, api);
    if (!this.valid(r)) return false;
    // 与 gpui `ListState::splice` 一样平移顶部行：列表卸载期间增删，挂回来仍停在原来那条上。
    const at = this.top.item_ix;
    if (at >= r.end) this.top = { ...this.top, item_ix: at - (r.end - r.start) + count };
    else if (at >= r.start) this.top = { item_ix: r.start, offset_in_item: 0 };
    this.rows.set([...rows.slice(0, r.start), ...this.fresh(count), ...rows.slice(r.end)]);
    return true;
  }

  item_count(): number {
    this.live("item_count");
    return this.rows().length;
  }
  is_following_tail(): boolean {
    this.live("is_following_tail");
    return this.following();
  }
  is_scrolled_up(): boolean {
    this.live("is_scrolled_up");
    return this.overflow() && !this.following();
  }
  logical_scroll_top(): { item_ix: number; offset_in_item: number } {
    this.live("logical_scroll_top");
    return { ...this.top };
  }
  reset(item_count: unknown): void {
    this.mutate("reset");
    if (!isIndex(item_count)) throw new TypeError("MessageScrollerState.reset expects a non-negative integer");
    this.checkTotal(item_count, "reset");
    this.rows.set(this.fresh(item_count));
    this.following.set(true);
    this.top = { item_ix: item_count, offset_in_item: 0 };
    this.ref?.scrollToEnd({ animated: false });
  }
  splice(value: unknown, count: unknown): boolean {
    this.mutate("splice");
    const message = "MessageScrollerState.splice expects an ItemRange and a non-negative integer count";
    if (!isIndex(count)) throw new TypeError(message);
    return this.replace(range(value, message), count, "splice");
  }
  append(count: unknown): boolean {
    this.mutate("append");
    if (!isIndex(count)) throw new TypeError("MessageScrollerState.append expects a non-negative integer");
    const end = this.rows().length;
    return this.replace({ start: end, end }, count, "append");
  }
  prepend(count: unknown): boolean {
    this.mutate("prepend");
    if (!isIndex(count)) throw new TypeError("MessageScrollerState.prepend expects a non-negative integer");
    return this.replace({ start: 0, end: 0 }, count, "prepend");
  }
  remeasure(): void {
    this.mutate("remeasure");
    this.measured.update((v) => v + 1);
  }
  remeasure_items(value: unknown): boolean {
    this.mutate("remeasure_items");
    const message = "MessageScrollerState.remeasure_items expects an ItemRange of non-negative integer start and end";
    if (!this.valid(range(value, message))) return false;
    this.measured.update((v) => v + 1);
    return true;
  }
  scroll_to_item(index: unknown): boolean {
    this.mutate("scroll_to_item");
    if (!isIndex(index)) throw new TypeError("MessageScrollerState.scroll_to_item expects a non-negative integer");
    if (index >= this.rows().length) return false;
    this.following.set(index === this.rows().length - 1);
    this.top = { item_ix: index, offset_in_item: 0 };
    this.ref?.scrollToIndex({ index, animated: false });
    return true;
  }
  scroll_to_end(): void {
    this.mutate("scroll_to_end");
    this.following.set(true);
    this.ref?.scrollToEnd({ animated: false });
  }
  release(): boolean {
    if (this.released) return false;
    const current = phase();
    if (current === "render") throw new TypeError("MessageScrollerState.release is not allowed during the `render` phase");
    this.released = true;
    this.ref = undefined;
    return true;
  }

  /** 列表滚动时回填跟随状态与顶部行。 */
  scrolled(e: ScrollInfo): void {
    this.overflow.set(e.contentSize.height > e.size.height + 1);
    this.following.set(e.offset.y + e.size.height >= e.contentSize.height - 4);
    void this.ref?.measureScrollPosition().then((at) => {
      if (at) this.top = { item_ix: at.index, offset_in_item: at.offset };
    });
  }
}

function Row(props: { owner: Accessor<Node>; index: Accessor<number>; last: Accessor<boolean>; ink: Accessor<Style> }) {
  const nodes = computed((): Node[] => {
    const node = props.owner();
    const state = node.props.state as MessageScrollerState;
    const render = node.props.render_item as (index: number) => unknown;
    const index = props.index();
    state.measured();
    if (index >= state.rows().length) return [];
    try {
      return inLayout(node, () =>
        inPass(() => {
          const produced = (render as (index: number, cx: unknown) => unknown)(index, callContext(ownerOf(node)));
          if (produced === undefined || produced === null) return [];
          const row = rootNode(produced);
          // 行内事件继续向滚动区祖先冒泡。
          row.parent = node;
          return [row];
        }),
      );
    } catch (error) {
      report("MessageScroller row renderer", error);
      return [text(`Failed to render message row: ${error instanceof Error ? error.message : String(error)}`)];
    }
  });
  return (
    <View
      style={{
        flexDirection: "column",
        paddingLeft: 12,
        paddingRight: 12,
        paddingTop: props.index() === 0 ? 8 : 0,
        paddingBottom: props.last() ? 8 : 32,
      }}
    >
      <Kids of={nodes} ink={props.ink} />
    </View>
  );
}

function ScrollerView(props: DrawProps) {
  const p = () => props.node().props;
  const state = () => p().state as MessageScrollerState;
  const source = computed(() => {
    const rows = state().rows();
    return { length: rows.length, at: (index: number) => rows[index]! };
  });
  const jump = () => p().jump_button !== false && state().overflow() && !state().following();
  const jumpLabel = () => (p().jump_button_label as string | undefined) ?? "Jump to latest";
  // 阅读位置归状态对象（gpui 的 `ListState`）：离开末尾后重新挂载要停在原处。
  const away = untracked(() => (state().following() ? null : { ...state().top }));
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      role="region"
      style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, width: "100%", minHeight: 0, minWidth: 0, ...props.frame.style }}
    >
      <List
        each={source()}
        keyExtractor={(row: number) => String(row)}
        initialScrollAtEnd={away === null}
        maintainVisibleContentPosition={{ autoscrollToBottomThreshold: 0.1 }}
        scrollbar={p().scrollbar !== false}
        ref={(ref: ListRef) => {
          state().ref = ref;
          if (away) ref.scrollToIndex({ index: away.item_ix, viewOffset: -away.offset_in_item, animated: false });
        }}
        onScroll={(e: ScrollInfo) => state().scrolled(e)}
        style={{ flexGrow: 1, flexShrink: 1, minHeight: 0, minWidth: 0 }}
      >
        {(_row: Accessor<number>, index: Accessor<number>) => (
          <Row owner={props.node} index={index} last={() => index() === state().rows().length - 1} ink={props.ink} />
        )}
      </List>
      <If when={jump()}>
        <View style={{ position: "absolute", left: 0, right: 0, bottom: 12, alignItems: "center", pointerEvents: "box-none" }}>
          <View
            role="button"
            testID="gpui-jump-latest"
            accessibilityLabel={jumpLabel()}
            onPress={() => run("event", () => state().scroll_to_end())}
            style={{
              flexDirection: "row",
              alignItems: "center",
              columnGap: 6,
              height: 28,
              paddingLeft: 12,
              paddingRight: 12,
              borderRadius: radius().lg * 2,
              borderWidth: 1,
              borderColor: colors().border,
              backgroundColor: colors().background,
              boxShadow: "0 2px 8px #00000026",
            }}
            hoverStyle={{ backgroundColor: colors().muted }}
          >
            <Image
              src={resolveAsset("icons/arrow-down.svg")}
              accessibilityElementsHidden
              style={{ width: 14, height: 14, tintColor: colors().foreground }}
            />
            <Text style={label({ ...props.ink(), color: colors().foreground, fontSize: 12, lineHeight: 16 })}>{jumpLabel()}</Text>
          </View>
        </View>
      </If>
    </View>
  );
}

const scroller = component("component.MessageScroller", {
  draw: ScrollerView,
  methods: {
    child: noChildren("MessageScroller does not accept children"),
    scrollbar: set("scrollbar", (v) => bool(v, "MessageScroller.scrollbar expects one boolean")),
    jump_button: set("jump_button", (v) => bool(v, "MessageScroller.jump_button expects one boolean")),
    jump_button_label: set("jump_button_label", (v) => filled(v, "MessageScroller.jump_button_label expects non-empty text")),
  },
});

provide("gpui-component", {
  MessageScrollerState: { new: (item_count: unknown) => new MessageScrollerState(item_count) },
  MessageScroller: {
    new: (id: unknown, state: unknown, render_item: unknown) => {
      const message = "MessageScroller expects a non-empty id, MessageScrollerState, and row renderer";
      if (!(state instanceof MessageScrollerState) || typeof render_item !== "function") throw new TypeError(message);
      const element = scroller(filled(id, message));
      element.node.props.state = state;
      element.node.props.render_item = render_item;
      return element;
    },
  },
});
