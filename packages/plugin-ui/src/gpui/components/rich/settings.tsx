// `Settings` / `SettingPage` / `SettingGroup` / `SettingItem`：页面数据只登记，由 `Settings` 统一画侧栏、搜索与内容。
import { type Accessor, computed, Image, type JSX, Scroll, signal, Text, untracked, View, type ViewRef, type ViewStyle } from "nsh";
import { Button as BaseButton, Input as BaseInput, ResizablePanel, ResizablePanelGroup } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import { resolveAsset } from "../../assets";
import type { Element, Node } from "../../element";
import { Slot } from "../../render/draw";
import { splitStyle, textStyle } from "../../render/text";
import { bodySize, colors } from "../../theme";
import { component, type DrawProps, type Method, provide } from "../registry";
import { boolean, carriesData, focusRing, nonEmpty, oneOf, prop, refuse, string, typed, words } from "./common";

interface ItemView {
  index: number;
  node: Node;
}
interface GroupView {
  index: number;
  node: Node;
  items: ItemView[];
}
interface PageView {
  index: number;
  node: Node;
  groups: GroupView[];
}

/** 搜索只匹配项目的标题、说明与关键词；没有命中项目的组与页不显示。 */
function matches(node: Node, query: string): boolean {
  if (!query) return true;
  const { title, description, keywords } = node.props as { title: string; description?: string; keywords?: string[] };
  return [title, description ?? "", ...(keywords ?? [])].some((text) => text.toLowerCase().includes(query));
}

function visible(root: Node, query: string): PageView[] {
  return root.kids
    .map((page, index) => ({
      index,
      node: page,
      groups: page.kids
        .map((group, at) => ({
          index: at,
          node: group,
          items: group.kids.map((item, i) => ({ index: i, node: item })).filter((item) => matches(item.node, query)),
        }))
        .filter((group) => group.items.length > 0),
    }))
    .filter((page) => page.groups.length > 0);
}

const title = (node: Node) => node.props.title as string | undefined;

/** 行高是 gpui 默认的 1.618 倍字号。 */
const muted = () => ({ color: colors().muted_foreground, fontSize: 14, lineHeight: 23 });

function Chevron(props: { open: boolean }) {
  return (
    <Image
      src={resolveAsset(`icons/${props.open ? "chevron-down" : "chevron-right"}.svg`)}
      accessibilityElementsHidden
      style={{ width: 14, height: 14, flexShrink: 0, tintColor: colors().muted_foreground }}
    />
  );
}

function MenuButton(props: { label: string; active: boolean; size: number; onPress: () => void; children?: JSX.Element; testID?: string; expanded?: boolean }) {
  return (
    <BaseButton
      testID={props.testID}
      accessibilityLabel={props.label}
      accessibilityState={{ selected: props.active, expanded: props.expanded }}
      onPress={props.onPress}
      style={{
        flexDirection: "row",
        alignItems: "center",
        columnGap: 6,
        minHeight: 28,
        paddingLeft: 8,
        paddingRight: 8,
        borderRadius: uiTheme().radius.md,
        backgroundColor: props.active ? colors().border : "#00000000",
      }}
      hoverStyle={{ backgroundColor: withAlpha(colors().border, 0.8) }}
      focusStyle={focusRing()}
    >
      <Text
        style={{ numberOfLines: 1, flexGrow: 1, flexShrink: 1, minWidth: 0, textAlign: "left", fontSize: props.size, lineHeight: props.size + 6, color: colors().foreground, fontWeight: props.active ? "500" : "400" }}
      >
        {props.label}
      </Text>
      {props.children}
    </BaseButton>
  );
}

function Item(props: { item: Accessor<ItemView>; stacked: boolean; ink: DrawProps["ink"] }) {
  const node = () => props.item().node;
  const vertical = () => props.stacked || node().props.layout === "vertical";
  const disabled = () => node().props.disabled === true;
  return (
    <View
      testID={`setting:${title(node())}`}
      accessibilityState={{ disabled: disabled() }}
      style={{
        width: "100%",
        flexDirection: vertical() ? "column" : "row",
        justifyContent: "space-between",
        alignItems: vertical() ? "stretch" : "center",
        columnGap: 12,
        rowGap: 12,
        opacity: disabled() ? 0.5 : 1,
        pointerEvents: disabled() ? "none" : "auto",
      }}
    >
      <View style={{ flexDirection: "column", minWidth: 0, ...(vertical() ? { width: "100%" } : { flexGrow: 1, flexShrink: 1, maxWidth: "60%" }) }}>
        <Text style={{ fontSize: 14, lineHeight: 23, color: colors().foreground }}>{title(node())}</Text>
        <If when={node().props.description}>
          <Text style={muted()}>{node().props.description as string}</Text>
        </If>
      </View>
      {/* 元素自身的样式作用在字段上。 */}
      <View style={{ flexDirection: "column", alignItems: vertical() ? "stretch" : "flex-end", minWidth: 0, flexShrink: 1, ...splitStyle(node().style).box }}>
        <If
          when={node().slots.content}
          else={<Text style={{ color: colors().destructive, fontSize: 12, lineHeight: 16 }}>SettingItem requires content(element)</Text>}
        >
          <Slot node={node} name="content" ink={props.ink} />
        </If>
      </View>
    </View>
  );
}

function Group(props: { group: Accessor<GroupView>; stacked: boolean; ink: DrawProps["ink"]; attach: (ref: ViewRef) => void }) {
  const node = () => props.group().node;
  return (
    <View ref={props.attach} style={{ flexDirection: "column", rowGap: 16, width: "100%", paddingTop: 16, paddingBottom: 16, ...splitStyle(node().style).box }}>
      <If when={title(node())}>
        <View style={{ flexDirection: "column", rowGap: 4 }}>
          <Text style={{ ...muted(), fontSize: bodySize(), lineHeight: bodySize() + 4 }}>{title(node())}</Text>
          <If when={node().props.description}>
            <Text style={muted()}>{node().props.description as string}</Text>
          </If>
        </View>
      </If>
      <Each of={props.group().items} key={(item: ItemView) => item.index}>
        {(item: Accessor<ItemView>) => <Item item={item} stacked={props.stacked} ink={props.ink} />}
      </Each>
    </View>
  );
}

/** 内容区窄于此宽度时项目改为上下排。 */
const STACKED_BELOW = 480;

function SettingsView(props: DrawProps) {
  const root = () => props.node();
  const initial = untracked(() => root().props);
  const query = signal("");
  const selected = signal<number>((initial.default_selected_page as number | undefined) ?? 0);
  const current = signal<number | null>(null);
  const toggled = signal<Readonly<Record<number, boolean>>>({});
  const dragged = signal<number | null>(null);
  const contentWidth = signal(STACKED_BELOW);
  const groupRefs = new Map<number, ViewRef>();
  const pages = computed(() => visible(root(), query().trim().toLowerCase()));
  const active = computed(() => pages().find((page) => page.index === selected()) ?? pages()[0]);
  const range = () => (root().props.sidebar_size_range as [number, number] | undefined) ?? [160, 360];
  const width = () => dragged() ?? (root().props.sidebar_width as number | undefined) ?? 250;
  const size = () => root().props.size as string | undefined;
  const menuFont = () => (size() === "xsmall" || size() === "small" ? 12 : 14);
  const isOpen = (page: PageView) => toggled()[page.index] ?? (page.node.props.default_open === true);
  const openPage = (page: PageView) => {
    if (active()?.index === page.index) toggled.set({ ...toggled(), [page.index]: !isOpen(page) });
    else {
      groupRefs.clear();
      current.set(null);
      selected.set(page.index);
    }
  };
  const openGroup = (page: PageView, group: number) => {
    if (active()?.index !== page.index) {
      groupRefs.clear();
      selected.set(page.index);
    }
    current.set(group);
    queueMicrotask(() => groupRefs.get(group)?.reveal());
  };

  // Settings 不接受样式，与 gpui 一样画出错误而不是忽略。
  if (untracked(() => Object.keys(root().style).length))
    return <Text style={{ color: colors().destructive, fontSize: 12, lineHeight: 16 }}>{carriesData("Settings")}</Text>;

  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      style={{ width: "100%", height: "100%", minHeight: 0, overflow: "hidden" }}
    >
      <ResizablePanelGroup handleStyle={{ backgroundColor: colors().border }} handleAccessibilityLabel={words("Resize sidebar", "调整侧栏宽度")}>
        <ResizablePanel
          size={width()}
          minSize={range()[0]}
          maxSize={range()[1]}
          fixed
          onResize={({ size: next }: { size: number }) => dragged.set(next)}
          style={{ flexDirection: "column", rowGap: 12, padding: 12, backgroundColor: withAlpha(colors().muted, 0.5) }}
        >
          <View
            style={{
              flexDirection: "row",
              alignItems: "center",
              columnGap: 6,
              height: 32,
              paddingLeft: 8,
              paddingRight: 4,
              borderWidth: 1,
              borderColor: colors().input,
              borderRadius: uiTheme().radius.md,
              backgroundColor: colors().background,
            }}
          >
            <Image src={resolveAsset("icons/search.svg")} accessibilityElementsHidden style={{ width: 14, height: 14, tintColor: colors().muted_foreground }} />
            <BaseInput
              testID="settings:search"
              value={query()}
              onChange={({ value }: { value: string }) => query.set(value)}
              placeholder={words("Search...", "搜索...")}
              accessibilityLabel={words("Search settings", "搜索设置")}
              autoCapitalize="none"
              autoCorrect={false}
              style={{ flexGrow: 1, flexShrink: 1, minWidth: 0, height: 30, fontSize: menuFont(), color: colors().foreground }}
            />
          </View>
          <Scroll style={{ flexGrow: 1, flexShrink: 1, minHeight: 0 }} contentStyle={{ flexDirection: "column", rowGap: 8 }}>
            <Each of={pages()} key={(page: PageView) => page.index}>
              {(page: Accessor<PageView>) => {
                const titled = () => page().groups.filter((group) => title(group.node));
                const expandable = () => page().groups.length > 1 && titled().length > 0;
                const isActive = () => active()?.index === page().index;
                return (
                  <View style={{ flexDirection: "column", rowGap: 4 }}>
                    <MenuButton
                      testID={`settings:page:${title(page().node)}`}
                      label={title(page().node)!}
                      active={isActive() && (!expandable() || current() === null)}
                      expanded={expandable() ? isOpen(page()) : undefined}
                      size={menuFont()}
                      onPress={() => openPage(page())}
                    >
                      <If when={expandable()}>
                        <Chevron open={isOpen(page())} />
                      </If>
                    </MenuButton>
                    <If when={expandable() && isOpen(page())}>
                      <View style={{ flexDirection: "column", rowGap: 4, marginLeft: 14, paddingLeft: 10, paddingTop: 2, paddingBottom: 2, borderLeftWidth: 1, borderColor: colors().border }}>
                        <Each of={titled()} key={(group: GroupView) => group.index}>
                          {(group: Accessor<GroupView>) => (
                            <MenuButton
                              testID={`settings:group:${title(group().node)}`}
                              label={title(group().node)!}
                              active={isActive() && current() === group().index}
                              size={menuFont()}
                              onPress={() => openGroup(page(), group().index)}
                            />
                          )}
                        </Each>
                      </View>
                    </If>
                  </View>
                );
              }}
            </Each>
          </Scroll>
        </ResizablePanel>
        <ResizablePanel minSize={120} style={{ flexDirection: "column", backgroundColor: colors().background }}>
          <View
            onLayout={({ bounds }) => contentWidth.set(bounds.size.width)}
            style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, minHeight: 0, width: "100%" }}
          >
            <If
              when={active()}
              else={
                <View style={{ flexGrow: 1, alignItems: "center", justifyContent: "center", rowGap: 4, padding: 16 }}>
                  <Text style={{ fontSize: 14, lineHeight: 20, color: colors().foreground, fontWeight: "600" }}>{words("No matching settings", "没有匹配的设置")}</Text>
                  <Text style={muted()}>{words("Try a different keyword.", "试试其他关键词。")}</Text>
                </View>
              }
            >
              <View style={{ flexDirection: "column", rowGap: 12, padding: 16, borderBottomWidth: 1, borderColor: colors().border }}>
                <View style={{ flexDirection: "row", alignItems: "center", flexWrap: "wrap", columnGap: 4 }}>
                  <Text role="header" style={textStyle({ fontSize: bodySize(), color: colors().foreground }) as ViewStyle}>
                    {title(active()!.node)}
                  </Text>
                  <Slot node={() => active()!.node} name="content" ink={props.ink} />
                </View>
                <If when={active()?.node.props.description}>
                  <Text style={muted()}>{active()!.node.props.description as string}</Text>
                </If>
              </View>
              <Scroll style={{ flexGrow: 1, flexShrink: 1, minHeight: 0 }} contentStyle={{ flexDirection: "column", paddingLeft: 16, paddingRight: 16 }}>
                {/* 按页做键：换页时项目内的原生状态不串用。 */}
                <Each of={active() ? [active()!] : []} key={(page: PageView) => page.index}>
                  {(page: Accessor<PageView>) => (
                    <Each of={page().groups} key={(group: GroupView) => group.index}>
                      {(group: Accessor<GroupView>) => (
                        <Group
                          group={group}
                          stacked={contentWidth() < STACKED_BELOW}
                          ink={props.ink}
                          attach={(ref) => groupRefs.set(untracked(() => group().index), ref)}
                        />
                      )}
                    </Each>
                  )}
                </Each>
              </Scroll>
            </If>
          </View>
        </ResizablePanel>
      </ResizablePanelGroup>
    </View>
  );
}

/** 只在父组件里有画面；单独放置时报出来。 */
const orphan = (name: string, parent: string) => () => (
  <Text style={{ color: colors().destructive, fontSize: 12, lineHeight: 16 }}>{`${name} must be a child of ${parent}`}</Text>
);

/** 非空文字方法（title / description）。 */
const text = (name: string): Method => prop(name, (v) => nonEmpty(v, `${name} expects non-empty text`));
const flag = (name: string): Method => prop(name, (v) => boolean(v, `${name} expects boolean`));
const positive = (value: unknown, name: string): number => {
  if (typeof value !== "number" || !Number.isFinite(value) || value <= 0) throw new TypeError(`${name} must be a positive finite number`);
  return value;
};

const item = component("component.SettingItem", {
  draw: orphan("SettingItem", "SettingGroup"),
  methods: {
    ...refuse("SettingItem", "disabled"),
    child: (() => {
      throw new TypeError("SettingItem does not accept children");
    }) as Method,
    description: prop("description", (v) => string(v, "description")),
    layout: prop("layout", (v) => oneOf(v, ["horizontal", "vertical"] as const, "layout expects horizontal or vertical")),
    keywords: prop("keywords", (v) => {
      if (!Array.isArray(v) || !v.every((word) => typeof word === "string")) throw new TypeError("keywords expects string array");
      return v;
    }),
    disabled: prop("disabled", (v) => boolean(v, "disabled")),
  },
});
const group = component("component.SettingGroup", {
  draw: orphan("SettingGroup", "SettingPage"),
  methods: {
    ...refuse("SettingGroup"),
    title: text("title"),
    description: text("description"),
    child: typed("SettingGroup", ["SettingItem"]),
  },
});
// `resettable` 与 gpui 一致：脚本字段没有默认值，重置按钮永远不会出现。
const page = component("component.SettingPage", {
  draw: orphan("SettingPage", "Settings"),
  methods: {
    ...refuse("SettingPage"),
    description: text("description"),
    default_open: flag("default_open"),
    resettable: flag("resettable"),
    child: typed("SettingPage", ["SettingGroup"]),
  },
});
const settings = component("component.Settings", {
  draw: SettingsView,
  methods: {
    ...refuse("Settings"),
    size: prop("size", (v) => oneOf(v, ["xsmall", "small", "medium", "large"] as const, "size expects semantic size")),
    sidebar_width: prop("sidebar_width", (v) => positive(v, "sidebar_width")),
    sidebar_size_range: function (this: Element, min: unknown, max: unknown) {
      const low = positive(min, "minimum");
      const high = positive(max, "maximum");
      if (low > high) throw new TypeError("minimum must not exceed maximum");
      this.node.props.sidebar_size_range = [low, high];
      return this;
    } as Method,
    default_selected_page: prop("default_selected_page", (v) => {
      if (typeof v !== "number" || !Number.isInteger(v) || v < 0) throw new TypeError("default_selected_page expects a nonnegative integer");
      return v;
    }),
    child: typed("Settings", ["SettingPage"], ["SettingPage"]),
  },
});

const named = (make: () => Element, api: string) => ({
  new: (value: unknown): Element => {
    const element = make();
    element.node.props.title = nonEmpty(value, `${api} expects non-empty title`);
    return element;
  },
});

provide("gpui-component", {
  Settings: { new: (id: unknown) => settings(nonEmpty(id, "Settings expects non-empty id")) },
  SettingPage: named(page, "SettingPage"),
  SettingGroup: { new: () => group() },
  SettingItem: named(item, "SettingItem"),
});
