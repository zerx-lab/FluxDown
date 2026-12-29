// Tooltip / Menu / MenuBar / NativeMenu* / DropdownMenu / DropdownButton。
// 菜单都用 `nsh/base` 的 Menu 画在视图内：键盘、焦点归还与靠边翻转由它负责。
import { View, type ViewStyle } from "nsh";
import { Menu, MenuItem, MenuSeparator } from "nsh/base";
import { tooltip } from "../../../ui";
import type { Element, Node } from "../../element";
import { bubble, call, dispatchAction } from "../../render/events";
import { dispatchFromRoots } from "../../render/view_root";
import { colors } from "../../theme";
import type { ComponentSize } from "../button";
import { component, type DrawProps, elementId, type Method, provide } from "../registry";
import {
  clickEvent, Face, flag, Glyph, indexed, type Entry, Label, noChildren, nonEmpty, on, oneOf, partName, passive, popup, popupInk, refuse, sizeMethod, typed,
} from "./common";

const ITEM_CLASS = "flex-row items-center gap-2 rounded-sm px-2 py-1 focus:bg-muted disabled:opacity-50";
const panel = (): ViewStyle => ({ ...popup(), padding: 4, minWidth: 160, maxWidth: 320, maxHeight: 320 });

/** 菜单项的动作从触发处沿祖先派发；没有处理器时交给全局派发。 */
function dispatch(source: Node, action: string): void {
  if (dispatchAction(source, action) === null) dispatchFromRoots(action);
}

function Row(props: { label: string; checked?: boolean; disabled?: boolean; onSelect: () => void }) {
  return (
    <MenuItem checked={props.checked} disabled={props.disabled} onSelect={() => props.onSelect()} class={ITEM_CLASS}>
      <View style={{ width: 14, height: 14, flexShrink: 0 }}>
        <If when={props.checked === true}>
          <Glyph name="check" color={colors().surface_foreground} size={14} />
        </If>
      </View>
      <Label ink={popupInk} text={props.label} style={{ numberOfLines: 1, flexShrink: 1 }} />
    </MenuItem>
  );
}

function Separator() {
  return <MenuSeparator style={{ height: 1, marginTop: 4, marginBottom: 4, backgroundColor: colors().border }} />;
}

/** `MenuItem` / `NativeMenuItem` 与分隔线。 */
function Entries(props: { entries: readonly Node[]; source: () => Node }) {
  return (
    <Each of={indexed(props.entries)} key={(e: Entry) => e.i}>
      {(entry) => (
        <If when={!partName(entry().node)!.endsWith("Separator")} else={<Separator />}>
          <Row
            label={entry().node.props.label as string}
            checked={entry().node.props.checked as boolean | undefined}
            disabled={entry().node.props.disabled === true}
            onSelect={() => dispatch(props.source(), entry().node.props.action as string)}
          />
        </If>
      )}
    </Each>
  );
}

/** 只承载数据：单独画出来什么也没有，由父组件读取。 */
const Nothing = () => <></>;

// ---- Tooltip。

function TooltipView(props: DrawProps) {
  const p = () => props.node().props;
  return (
    <View {...props.frame.events} style={{ flexDirection: "row", flexShrink: 1, minWidth: 0, ...props.frame.style }}>
      <Face
        ink={props.ink}
        testID={props.node().key ?? undefined}
        label={p().label as string}
        accessibilityLabel={p().label as string}
        tooltip={tooltip(p().text as string)}
        // 触发器本身没有点击回调；给空处理器只为成为可聚焦的按钮。
        onPress={() => bubble(props.node(), "on_click", clickEvent(), `tooltip:${props.node().key}`)}
      />
    </View>
  );
}

// ---- MenuBar。

function MenuBarView(props: DrawProps) {
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      role="menubar"
      accessibilityLabel={props.node().props.label as string}
      style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", columnGap: 2, ...props.frame.style }}
    >
      <Each of={indexed(props.node().kids)} key={(e: Entry) => e.i}>
        {(entry) => (
          <Menu
            margin={8}
            popupStyle={panel()}
            trigger={
              <Face
                ink={props.ink}
                variant="ghost"
                size="small"
                testID={`menubar:${entry().node.props.label}`}
                label={entry().node.props.label as string}
                disabled={entry().node.props.disabled === true}
              />
            }
          >
            <Entries entries={entry().node.kids} source={props.node} />
          </Menu>
        )}
      </Each>
    </View>
  );
}

// ---- NativeMenuTrigger：视图内弹出层代替系统菜单。

function NativeTriggerView(props: DrawProps) {
  const p = () => props.node().props;
  return (
    <View {...props.frame.events} style={{ flexDirection: "row", flexShrink: 1, minWidth: 0, ...props.frame.style }}>
      <Menu
        margin={8}
        popupStyle={panel()}
        trigger={<Face ink={props.ink} testID={props.node().key ?? undefined} label={p().label as string} disabled={p().disabled === true} />}
      >
        <Entries entries={props.node().kids} source={props.node} />
      </Menu>
    </View>
  );
}

// ---- DropdownMenu / DropdownButton。

interface Command {
  label: string;
  callback: (...args: unknown[]) => void;
}

const commands = (node: Node) => (node.props.items as Command[] | undefined) ?? [];

function Commands(props: { node: () => Node; api: string }) {
  return (
    <Each of={commands(props.node()).map((command, i) => ({ i, command }))} key={(e: { i: number; command: Command }) => e.i}>
      {(entry) => <Row label={entry().command.label} onSelect={() => call(props.node(), props.api, entry().command.callback)} />}
    </Each>
  );
}

function DropdownMenuView(props: DrawProps) {
  return (
    <View {...props.frame.events} style={{ flexDirection: "row", flexShrink: 1, minWidth: 0, ...props.frame.style }}>
      <Menu
        margin={8}
        popupStyle={panel()}
        trigger={<Face ink={props.ink} testID={props.node().key ?? undefined} label={props.node().props.label as string} />}
      >
        <Commands node={props.node} api="DropdownMenu.item" />
      </Menu>
    </View>
  );
}

const PLACEMENT = {
  top_right: { placement: "bottom", align: "end" },
  top_left: { placement: "bottom", align: "start" },
  bottom_right: { placement: "top", align: "end" },
  bottom_left: { placement: "top", align: "start" },
} as const;

function DropdownButtonView(props: DrawProps) {
  const node = () => props.node();
  const p = () => node().props;
  const variant = () => (p().variant as string | undefined) ?? "default";
  const outline = () => p().outline === true;
  const size = () => (p().size as ComponentSize | undefined) ?? "medium";
  const off = () => p().disabled === true;
  const anchor = () => PLACEMENT[(p().menu_anchor as keyof typeof PLACEMENT | undefined) ?? "top_right"];
  const label = () => p().label as string;
  return (
    <View {...passive(props.frame.events)} testID={props.frame.testID} style={{ flexDirection: "row", alignItems: "center", flexShrink: 1, minWidth: 0, ...props.frame.style }}>
      <Face
        ink={props.ink}
        testID={`dropdown:${node().key}`}
        label={label()}
        variant={variant()}
        outline={outline()}
        size={size()}
        disabled={off()}
        selected={p().selected === true}
        style={{ borderTopRightRadius: 0, borderBottomRightRadius: 0 }}
        onPress={() => {
          const handler = node().on.on_click;
          if (handler) call(node(), "DropdownButton.on_click", handler, clickEvent());
        }}
      />
      <Menu
        placement={anchor().placement}
        align={anchor().align}
        margin={8}
        popupStyle={panel()}
        trigger={
          <Face
            ink={props.ink}
            testID={`dropdown-menu:${node().key}`}
            icon="chevron-down"
            accessibilityLabel={`${label()} ▾`}
            variant={variant()}
            outline={outline()}
            size={size()}
            disabled={off()}
            selected={p().selected === true}
            // 源码的菜单半边不画左边框：分隔线就是动作半边的右边框。
            style={{ borderTopLeftRadius: 0, borderBottomLeftRadius: 0, borderLeftWidth: 0 }}
          />
        }
      >
        <Commands node={node} api="DropdownButton.menu_item" />
      </Menu>
    </View>
  );
}

// ---- 注册。

const appendCommand = (api: string): Method =>
  function (this: Element, label: unknown, callback: unknown) {
    const text = nonEmpty(label, `${api}(label, callback) expects a non-empty label`);
    if (typeof callback !== "function") throw new TypeError(`${api}(label, callback) expects a callback`);
    ((this.node.props.items ??= []) as Command[]).push({ label: text, callback: callback as Command["callback"] });
    return this;
  } as Method;

/** 原生菜单没有“禁用且选中”的构造：与 gpui-shell 一样拒绝。 */
const nativeState = (name: "disabled" | "checked", other: "disabled" | "checked"): Method =>
  function (this: Element, value: unknown) {
    if (typeof value !== "boolean") throw new TypeError(`NativeMenuItem.${name}(value) expects boolean`);
    if (value && this.node.props[other] === true)
      throw new TypeError("NativeMenuItem cannot be both disabled and checked because the native API has no combined constructor");
    this.node.props[name] = value;
    return this;
  } as Method;

const tooltipComponent = component("component.Tooltip", {
  draw: TooltipView,
  methods: { ...refuse("Tooltip"), child: noChildren("Tooltip does not accept children") },
});
const menu = component("component.Menu", {
  draw: Nothing,
  methods: { ...refuse("Menu", "disabled"), disabled: flag("Menu", "disabled"), child: typed("Menu", "MenuItem", "MenuSeparator") },
});
const menuItem = component("component.MenuItem", {
  draw: Nothing,
  methods: { ...refuse("MenuItem", "disabled"), disabled: flag("MenuItem", "disabled"), checked: flag("MenuItem", "checked") },
});
const menuSeparator = component("component.MenuSeparator", { draw: Nothing, methods: refuse("MenuSeparator") });
const menuBar = component("component.MenuBar", { draw: MenuBarView, methods: { ...refuse("MenuBar"), child: typed("MenuBar", "Menu") } });
const nativeItem = component("component.NativeMenuItem", {
  draw: Nothing,
  methods: {
    ...refuse("NativeMenuItem", "disabled"),
    disabled: nativeState("disabled", "checked"),
    checked: nativeState("checked", "disabled"),
    action: function (this: Element, value: unknown) {
      this.node.props.action = nonEmpty(value, "NativeMenuItem.action(action) expects a non-empty action id");
      return this;
    } as Method,
  },
});
const nativeSeparator = component("component.NativeMenuSeparator", { draw: Nothing, methods: refuse("NativeMenuSeparator") });
const nativeTrigger = component("component.NativeMenuTrigger", {
  draw: NativeTriggerView,
  methods: {
    ...refuse("NativeMenuTrigger", "disabled"),
    disabled: flag("NativeMenuTrigger", "disabled"),
    on_effect_error: on("NativeMenuTrigger", "on_effect_error"),
    child: typed("NativeMenuTrigger", "NativeMenuItem", "NativeMenuSeparator"),
  },
});
const dropdownMenu = component("component.DropdownMenu", {
  draw: DropdownMenuView,
  methods: {
    ...refuse("DropdownMenu"),
    item: appendCommand("DropdownMenu.item"),
    child: noChildren("DropdownMenu accepts item(label, callback) methods only; ordinary and typed children are unsupported"),
  },
});
const dropdownButton = component("component.DropdownButton", {
  draw: DropdownButtonView,
  methods: {
    ...refuse("DropdownButton", "disabled", "selected", "on_click"),
    outline: function (this: Element) {
      this.node.props.outline = true;
      return this;
    } as Method,
    disabled: flag("DropdownButton", "disabled"),
    selected: flag("DropdownButton", "selected"),
    on_click: on("DropdownButton", "on_click"),
    size: sizeMethod,
    variant: oneOf("DropdownButton", "variant", ["primary", "secondary", "danger", "ghost"]),
    menu_anchor: oneOf("DropdownButton", "menu_anchor", Object.keys(PLACEMENT)),
    menu_item: appendCommand("DropdownButton.menu_item"),
    child: noChildren("DropdownButton does not accept children"),
  },
});

/** 带标签与动作名的菜单项构造器。 */
const actionItem = (create: typeof menuItem, name: string) => (label: unknown, action: unknown) => {
  const message = `${name} expects non-empty label and action id`;
  const element = create();
  element.node.props.label = nonEmpty(label, message);
  element.node.props.action = nonEmpty(action, message);
  return element;
};
const labeled = (create: typeof menu, message: string) => (label: unknown) => {
  const element = create();
  element.node.props.label = nonEmpty(label, message);
  return element;
};
const idLabel = (create: typeof menu, name: string) => (id: unknown, label: unknown) => {
  const element = create(elementId(id));
  element.node.props.label = nonEmpty(label, `${name}(id, label) expects a non-empty id and label`);
  return element;
};

provide("gpui-component", {
  Tooltip: {
    new: (id: unknown, label: unknown, text: unknown) => {
      const message = "Tooltip(id, label, text) expects non-empty strings";
      const element = tooltipComponent(nonEmpty(elementId(id), message));
      element.node.props.label = nonEmpty(label, message);
      element.node.props.text = nonEmpty(text, message);
      return element;
    },
  },
  Menu: { new: labeled(menu, "Menu(label) expects a non-empty label") },
  MenuItem: { new: actionItem(menuItem, "MenuItem") },
  MenuSeparator: { new: () => menuSeparator() },
  MenuBar: { new: labeled(menuBar, "MenuBar(label) expects a non-empty label") },
  NativeMenuItem: { new: actionItem(nativeItem, "NativeMenuItem") },
  NativeMenuSeparator: { new: () => nativeSeparator() },
  NativeMenuTrigger: { new: idLabel(nativeTrigger, "NativeMenuTrigger") },
  DropdownMenu: { new: idLabel(dropdownMenu, "DropdownMenu") },
  DropdownButton: { new: idLabel(dropdownButton, "DropdownButton") },
});
