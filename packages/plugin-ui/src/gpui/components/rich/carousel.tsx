// `Carousel` 家族与 `CarouselState`：滑动、吸附与键盘交给 `nsh/base` 的 Carousel。
import { context, effect, Image, signal, type Signal, untracked, View, type ViewStyle } from "nsh";
import {
  Button as BaseButton,
  Carousel as BaseCarousel,
  CarouselContent as BaseContent,
  CarouselItem as BaseItem,
  CarouselNext as BaseNext,
  CarouselPagination as BasePagination,
  CarouselPaginationItem as BaseDot,
  CarouselPrevious as BasePrevious,
} from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import { resolveAsset } from "../../assets";
import type { Element } from "../../element";
import { Kids } from "../../render/draw";
import { call } from "../../render/events";
import { textStyle } from "../../render/text";
import { colors } from "../../theme";
import { buttonLook, SIZES } from "../button";
import { component, type DrawProps, elementId, listen, type Method, provide } from "../registry";
import { boolean, callback, factory, focusRing, nonEmpty, oneOf, prop, refuse, RetainedState, stateOf, string, typed, whole, words } from "./common";

export class CarouselState extends RetainedState {
  readonly index: Signal<number>;
  readonly count: Signal<number>;
  /** 视口尺寸:前后控件相对它摆放,与 gpui 一样不把分页行算进去。 */
  readonly frame = signal<{ width: number; height: number } | undefined>(undefined);
  /** 根声明了 `selected_index` 时，选中项归脚本所有。 */
  controlled = false;
  listener: ((index: number) => void) | null = null;

  constructor(
    itemCount: number,
    selected: number | null,
    readonly axis: "horizontal" | "vertical",
    readonly looping: boolean,
  ) {
    super("CarouselState");
    this.count = signal(itemCount);
    this.index = signal(selected ?? 0);
  }

  /** 用户操作选中某项；越界时按是否循环回绕或忽略。 */
  select(next: number): void {
    const count = this.count();
    if (count === 0) return;
    const index = this.looping ? ((next % count) + count) % count : next;
    if (index < 0 || index >= count || index === this.index()) return;
    if (!this.controlled) this.index.set(index);
    this.listener?.(index);
  }
}

const createState = factory((item_count: unknown, selected?: unknown, axis?: unknown, looping?: unknown) => {
  const count = whole(item_count, 0, "CarouselState(item_count) expects a nonnegative integer");
  const index = selected === undefined || selected === null ? null : whole(selected, 0, "CarouselState selected_index expects a nonnegative integer");
  if (index !== null && index >= count) throw new TypeError("CarouselState selected_index must be within item_count");
  return new CarouselState(
    count,
    index,
    axis === undefined ? "horizontal" : oneOf(axis, ["horizontal", "vertical"] as const, "CarouselState axis expects horizontal or vertical"),
    looping === undefined ? false : boolean(looping, "CarouselState looping"),
  );
});

const stateProp = (props: DrawProps) => props.node().props.state as CarouselState;

/** 当前所在的根：部件在根内用原生控件，在根外自己驱动状态。 */
const Root = context<CarouselState | null>(null);

function Frame(props: DrawProps & { children: unknown; style?: ViewStyle }) {
  const state = () => stateProp(props);
  return (
    <BaseCarousel
      {...props.frame.events}
      testID={props.frame.testID}
      index={state().index()}
      axis={state().axis}
      looping={state().looping}
      accessibilityLabel={(props.node().props.accessibility_label as string | undefined) ?? words("Carousel", "轮播")}
      onChange={({ index }: { index: number }) => state().select(index)}
      hoverStyle={props.frame.hoverStyle}
      focusStyle={props.node().props.focus_ring === false ? props.frame.focusStyle : { ...focusRing(), ...props.frame.focusStyle }}
      style={{ position: "relative", width: "100%", flexDirection: "column", rowGap: 16, ...props.style }}
    >
      {props.children as never}
    </BaseCarousel>
  );
}

function CarouselView(props: DrawProps) {
  const state = stateProp(props);
  effect(() => {
    const node = props.node();
    const { item_count, selected_index } = node.props as { item_count?: number; selected_index?: number };
    state.listener = (index) => {
      const handler = props.node().on.on_change;
      if (handler) call(props.node(), "on_change", handler, index);
    };
    state.controlled = selected_index !== undefined;
    untracked(() => {
      if (item_count !== undefined && item_count !== state.count()) state.count.set(item_count);
      if (selected_index !== undefined && state.count() > 0) state.index.set(Math.min(selected_index, state.count() - 1));
    });
  });
  return (
    <Root.Provider value={state}>
      <Frame {...props} style={props.frame.style}>
        <Kids of={() => props.node().kids} ink={props.ink} />
      </Frame>
    </Root.Provider>
  );
}

function ContentView(props: DrawProps) {
  const state = stateProp(props);
  const inside = Root() === state;
  const vertical = () => state.axis === "vertical";
  const content = () => (
    <BaseContent
      {...props.frame.events}
      testID={props.frame.testID}
      onLayout={({ bounds }) => state.frame.set(bounds.size)}
      style={{
        width: "100%",
        minWidth: 0,
        ...(vertical() ? { height: "100%", minHeight: 0 } : null),
        flexDirection: vertical() ? "column" : "row",
        rowGap: 16,
        columnGap: 16,
        ...props.frame.style,
      }}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </BaseContent>
  );
  // 脱离根使用时仍需原生容器承载吸附与滑动。
  if (inside) return content();
  return (
    <Frame {...props} frame={{ ...props.frame, events: {}, testID: undefined }}>
      {content()}
    </Frame>
  );
}

function ItemView(props: DrawProps) {
  const state = stateProp(props);
  const index = () => props.node().props.index as number;
  return (
    <BaseItem
      {...props.frame.events}
      testID={props.frame.testID ?? (props.node().key || undefined)}
      accessibilityLabel={
        (props.node().props.accessibility_label as string | undefined) ??
        words(`Slide ${index() + 1} of ${state.count()}`, `第 ${index() + 1} 张，共 ${state.count()} 张`)
      }
      style={{
        flexShrink: 0,
        flexGrow: 0,
        width: "100%",
        minWidth: 0,
        ...(state.axis === "vertical" ? { height: "100%" } : null),
        ...props.frame.style,
      }}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </BaseItem>
  );
}

function ControlView(props: DrawProps & { next: boolean }) {
  const state = stateProp(props);
  const inside = Root() === state;
  const vertical = state.axis === "vertical";
  const metrics = () => SIZES[(props.node().props.size as keyof typeof SIZES | undefined) ?? "medium"];
  const size = () => metrics().height;
  const look = () => buttonLook("default", true);
  const disabled = () =>
    state.count() === 0 || (!state.looping && (props.next ? state.index() >= state.count() - 1 : state.index() <= 0));
  const label = () =>
    (props.node().props.accessibility_label as string | undefined) ??
    (props.next ? words("Next slide", "下一张") : words("Previous slide", "上一张"));
  const icon = vertical ? (props.next ? "chevron-down" : "chevron-up") : props.next ? "chevron-right" : "chevron-left";
  // gpui 把控件放在视口外侧，距边 16。
  const place = (): ViewStyle => {
    const frame = state.frame();
    if (vertical)
      return { left: "50%", marginLeft: -size() / 2, ...(props.next ? { top: frame ? frame.height + 16 : "100%" } : { top: -size() - 16 }) };
    return {
      top: frame ? (frame.height - size()) / 2 : "50%",
      ...(props.next ? { left: "100%", marginLeft: 16 } : { right: "100%", marginRight: 16 }),
    };
  };
  const style = (): ViewStyle => ({
    position: "absolute",
    ...place(),
    height: size(),
    minWidth: size(),
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "center",
    borderRadius: 9999,
    borderWidth: 1,
    borderColor: look().border,
    backgroundColor: colors().background,
    opacity: disabled() ? 0.5 : 1,
    ...props.frame.style,
  });
  const children = () => (
    <If
      when={props.node().kids.length > 0}
      else={
        <Image
          src={resolveAsset(`icons/${icon}.svg`)}
          accessibilityElementsHidden
          style={{ width: metrics().icon, height: metrics().icon, tintColor: look().foreground }}
        />
      }
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </If>
  );
  if (inside) {
    const Control = props.next ? BaseNext : BasePrevious;
    return (
      <Control
        {...props.frame.events}
        testID={props.frame.testID}
        accessibilityLabel={label()}
        style={style()}
        hoverStyle={disabled() ? undefined : ({ backgroundColor: look().hover, ...props.frame.hoverStyle } as ViewStyle)}
        activeStyle={disabled() ? undefined : ({ backgroundColor: look().active, ...props.frame.activeStyle } as ViewStyle)}
        focusStyle={{ ...focusRing(), ...props.frame.focusStyle }}
      >
        {children()}
      </Control>
    );
  }
  return (
    <BaseButton
      {...props.frame.events}
      testID={props.frame.testID}
      accessibilityLabel={label()}
      disabled={disabled()}
      onPress={() => state.select(state.index() + (props.next ? 1 : -1))}
      style={style()}
      hoverStyle={disabled() ? undefined : ({ backgroundColor: look().hover, ...props.frame.hoverStyle } as ViewStyle)}
      activeStyle={disabled() ? undefined : ({ backgroundColor: look().active, ...props.frame.activeStyle } as ViewStyle)}
      focusStyle={{ ...focusRing(), ...props.frame.focusStyle }}
    >
      {children()}
    </BaseButton>
  );
}

/** 根内的分页组用原生组件（指示项归属与读屏分组），根外退化为普通行。指示项是 gpui 的紧凑 xsmall 按钮,选中态是按下的浅底。 */
function PaginationView(props: DrawProps) {
  const style = () => ({ flexDirection: "row" as const, flexWrap: "wrap" as const, alignItems: "center" as const, justifyContent: "center" as const, columnGap: 8, rowGap: 8, ...props.frame.style });
  const label = () => (props.node().props.accessibility_label as string | undefined) ?? words("Carousel pagination", "轮播分页");
  const kids = () => <Kids of={() => props.node().kids} ink={props.ink} />;
  if (Root())
    return (
      <BasePagination {...props.frame.events} testID={props.frame.testID} accessibilityLabel={label()} style={style()}>
        {kids()}
      </BasePagination>
    );
  return (
    <View {...props.frame.events} testID={props.frame.testID} accessibilityLabel={label()} style={style()}>
      {kids()}
    </View>
  );
}

function PaginationItemView(props: DrawProps) {
  const state = stateProp(props);
  const inside = Root() === state;
  const index = () => props.node().props.index as number;
  const metrics = () => SIZES[(props.node().props.size as keyof typeof SIZES | undefined) ?? "xsmall"];
  const look = () => buttonLook("default", false);
  const selected = () => state.index() === index();
  const disabled = () => index() >= state.count();
  const label = () =>
    (props.node().props.accessibility_label as string | undefined) ?? words(`Go to slide ${index() + 1}`, `前往第 ${index() + 1} 张`);
  const style = (): ViewStyle => ({
    height: metrics().height,
    minWidth: metrics().height,
    paddingLeft: metrics().compact,
    paddingRight: metrics().compact,
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "center",
    borderRadius: uiTheme().radius.md,
    borderWidth: 1,
    borderColor: look().border,
    backgroundColor: selected() ? look().active : look().background,
    opacity: disabled() ? 0.5 : 1,
    ...props.frame.style,
  });
  // 字号随控件尺寸走,不继承页面正文字号;脚本在本节点上写的样式优先。
  const text = () => textStyle({ color: colors().foreground, ...props.ink(), fontSize: (props.node().style.fontSize as number | undefined) ?? metrics().font });
  const children = () => <Kids of={() => props.node().kids} ink={() => ({ ...props.ink(), ...(text() as object) })} />;
  if (inside)
    return (
      <BaseDot
        {...props.frame.events}
        testID={props.frame.testID ?? (props.node().key || undefined)}
        index={index()}
        accessibilityLabel={label()}
        style={style()}
        hoverStyle={props.frame.hoverStyle}
        activeStyle={props.frame.activeStyle}
        focusStyle={{ ...focusRing(), ...props.frame.focusStyle }}
      >
        {children()}
      </BaseDot>
    );
  return (
    <BaseButton
      {...props.frame.events}
      testID={props.frame.testID ?? (props.node().key || undefined)}
      accessibilityLabel={label()}
      accessibilityState={{ selected: selected(), disabled: disabled() }}
      disabled={disabled()}
      onPress={() => state.select(index())}
      style={style()}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
      focusStyle={{ ...focusRing(), ...props.frame.focusStyle }}
    >
      {children()}
    </BaseButton>
  );
}

const label = (owner: string): Method => prop("accessibility_label", (v) => string(v, `${owner}.accessibility_label`));
const size = (owner: string): Method =>
  prop("size", (v) => oneOf(v, ["xsmall", "small", "medium", "large"] as const, `${owner}.size(size) expects a semantic size`));

const root = component("component.Carousel", {
  draw: CarouselView,
  methods: {
    ...refuse("Carousel"),
    accessibility_label: label("Carousel"),
    focus_ring: prop("focus_ring", (v) => boolean(v, "Carousel.focus_ring")),
    item_count: prop("item_count", (v) => whole(v, 0, "Carousel.item_count(value) expects a nonnegative integer")),
    selected_index: prop("selected_index", (v) => whole(v, 0, "Carousel.selected_index(value) expects a nonnegative integer")),
    on_change: function (this: Element, handler: unknown) {
      callback(handler, "Carousel.on_change(callback) expects one callback");
      return (listen("on_change") as (this: Element, h: unknown) => Element).call(this, handler);
    } as Method,
    child: typed("Carousel", ["CarouselContent", "CarouselPrevious", "CarouselNext", "CarouselPagination"]),
  },
});
const content = component("component.CarouselContent", {
  draw: ContentView,
  methods: { ...refuse("CarouselContent"), child: typed("CarouselContent", ["CarouselItem"]) },
});
const item = component("component.CarouselItem", {
  draw: ItemView,
  methods: { ...refuse("CarouselItem"), accessibility_label: label("CarouselItem") },
});
const control = (kind: string, next: boolean) =>
  component(`component.${kind}`, {
    draw: (props) => <ControlView {...props} next={next} />,
    methods: { ...refuse(kind), accessibility_label: label(kind), size: size(kind) },
  });
const previous = control("CarouselPrevious", false);
const next = control("CarouselNext", true);
const pagination = component("component.CarouselPagination", {
  draw: PaginationView,
  methods: {
    ...refuse("CarouselPagination"),
    accessibility_label: label("CarouselPagination"),
    child: typed("CarouselPagination", ["CarouselPaginationItem"]),
  },
});
const paginationItem = component("component.CarouselPaginationItem", {
  draw: PaginationItemView,
  methods: { ...refuse("CarouselPaginationItem"), accessibility_label: label("CarouselPaginationItem"), size: size("CarouselPaginationItem") },
});

function withState(element: Element, value: unknown, api: string): Element {
  element.node.props.state = stateOf(value, CarouselState, api);
  return element;
}

function indexed(make: (key: string) => Element, api: string) {
  return {
    new: (id: unknown, index: unknown, value: unknown): Element => {
      const element = make(elementId(nonEmpty(id, `${api} expects a nonempty string id`)));
      element.node.props.index = whole(index, 0, `${api} index expects a nonnegative integer`);
      return withState(element, value, `${api}(id, index, state)`);
    },
  };
}

provide("gpui-component", {
  CarouselState: createState,
  Carousel: {
    new: (id: unknown, value: unknown) =>
      withState(root(elementId(nonEmpty(id, "Carousel expects a nonempty string id"))), value, "Carousel.new(id, state)"),
  },
  CarouselContent: { new: (value: unknown) => withState(content(), value, "CarouselContent.new(state)") },
  CarouselItem: indexed(item, "CarouselItem"),
  CarouselPrevious: { new: (value: unknown) => withState(previous(), value, "CarouselPrevious.new(state)") },
  CarouselNext: { new: (value: unknown) => withState(next(), value, "CarouselNext.new(state)") },
  CarouselPagination: { new: () => pagination() },
  CarouselPaginationItem: indexed(paginationItem, "CarouselPaginationItem"),
});
