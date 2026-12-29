// Select / Combobox（gpui-component 走 `nsh/base` Select；gpui-base 是只有语义与按键的根）。
import { computed, signal, Text, View, type ViewStyle } from "nsh";
import { Select as BaseSelect } from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import { callContext } from "../../context";
import { inLayout, inPass, type Node, rootNode } from "../../element";
import type { FocusHandle } from "../../handles";
import { Kids } from "../../render/draw";
import { call, ownerOf } from "../../render/events";
import { report } from "../../scope";
import { colors } from "../../theme";
import { component, type DrawProps, elementId, type Method, provide } from "../registry";
import { Broken, flag, Glyph, nonEmpty, on, pixels, popup, popupInk, refuse, string, words } from "./common";

interface Option {
  id: string;
  label: string;
  disabled: boolean;
  row: unknown;
}

/** 逐行取 `id` / `label`，缺字段的报错与 gpui-shell 一致。 */
function options(kind: string, rows: () => unknown): Option[] {
  const list = rows();
  if (!Array.isArray(list)) throw new TypeError(`${kind} rows() must return an array`);
  return list.map((row: unknown, index) => {
    const data = (row ?? {}) as { id?: unknown; label?: unknown; disabled?: unknown };
    if (typeof data.id !== "string") throw new TypeError(`${kind} row ${index} requires a string \`id\``);
    if (typeof data.label !== "string") throw new TypeError(`${kind} row ${index} requires a string \`label\``);
    return { id: data.id, label: data.label, disabled: data.disabled === true, row };
  });
}

function SelectView(props: DrawProps & { kind: "Select" | "Combobox" }) {
  const node = () => props.node();
  const p = () => node().props;
  const kind = props.kind;
  const value = signal<string | null>(null);
  let failure = "";
  const list = computed((): Option[] => {
    const view = node();
    const rows = view.props.rows as (cx: unknown) => unknown;
    try {
      failure = "";
      return inLayout(view, () => options(kind, () => rows(callContext(ownerOf(view)))));
    } catch (error) {
      failure = error instanceof Error ? error.message : String(error);
      report(`${kind} rows`, error);
      return [];
    }
  });
  const current = () => list().find((option) => option.id === value());

  /** `render_row` 返回元素就画它，返回 null 画标题。 */
  const custom = (id: string): Node | undefined => {
    const view = node();
    const render = view.props.render_row as ((row: unknown, cx: unknown) => unknown) | undefined;
    const option = list().find((o) => o.id === id);
    if (!render || !option) return undefined;
    try {
      return inLayout(view, () =>
        inPass(() => {
          const produced = render(option.row, callContext(ownerOf(view)));
          if (produced === undefined || produced === null) return undefined;
          const built = rootNode(produced);
          built.parent = view;
          return built;
        }),
      );
    } catch (error) {
      report(`${kind} row renderer`, error);
      return undefined;
    }
  };

  const choose = (next: string | null) => {
    value.set(next);
    if (next === null) return;
    if (kind === "Select") {
      const handler = node().on.on_select;
      if (handler) call(node(), "Select.on_select", handler, next);
      return;
    }
    for (const event of ["on_change", "on_confirm"] as const) {
      const handler = node().on[event];
      if (handler) call(node(), `Combobox.${event}`, handler, next);
    }
  };

  const placeholder = () => (p().placeholder as string | undefined) ?? words("Select…", "请选择…");
  const off = () => p().disabled === true;

  return (
    // 源码根元素是 `size_full`：占满父级，脚本的尺寸样式落在触发框上并靠左上。
    <View {...props.frame.events} style={{ flexDirection: "column", alignItems: "flex-start", alignSelf: "stretch", width: "100%", minWidth: 0 }}>
      <View style={{ flexDirection: "column", alignSelf: "stretch", minWidth: 0, maxWidth: "100%", ...props.frame.style }}>
      <If when={!(list().length === 0 && failure)} else={<Broken ink={props.ink} message={failure} />}>
        <BaseSelect
          testID={node().key ?? undefined}
          items={list().map((o) => ({ value: o.id, title: o.label, disabled: o.disabled }))}
          value={value()}
          disabled={off()}
          searchable={kind === "Combobox" && p().searchable !== false}
          searchPlaceholder={(p().search_placeholder as string | undefined) ?? words("Search…", "搜索…")}
          searchAccessibilityLabel={words("Search", "搜索")}
          accessibilityLabel={(p().accessibility_label as string | undefined) ?? placeholder()}
          placeholder={placeholder()}
          margin={8}
          onChange={({ value: next }) => choose(next)}
          style={{ alignSelf: "stretch", opacity: off() ? 0.5 : 1 }}
          trigger={
            <View
              style={{
                flexDirection: "row",
                alignItems: "center",
                justifyContent: "space-between",
                columnGap: 4,
                height: 32,
                minWidth: 0,
                paddingLeft: 12,
                paddingRight: 12,
                borderWidth: 1,
                borderColor: colors().input,
                borderRadius: uiTheme().radius.md,
                backgroundColor: colors().background,
              }}
            >
              <Text style={{ flexShrink: 1, numberOfLines: 1, fontSize: 14, lineHeight: 20, color: current() ? colors().foreground : colors().muted_foreground }}>
                {current()?.label ?? placeholder()}
              </Text>
              <Glyph name="chevron-down" color={colors().muted_foreground} size={14} />
            </View>
          }
          popupStyle={{ ...popup(), padding: 4, ...(p().menu_width === undefined ? null : { width: p().menu_width as number }) }}
          searchStyle={{ height: 32, paddingLeft: 8, fontSize: 14, color: colors().surface_foreground, placeholderColor: colors().muted_foreground, borderBottomWidth: 1, borderColor: colors().border }}
          listStyle={{ maxHeight: 280 }}
          itemClass="flex-row items-center rounded-sm px-2 py-1 focus:bg-muted selected:bg-muted disabled:opacity-50"
          empty={<Text style={{ padding: 8, fontSize: 14, color: colors().muted_foreground }}>{words("No results.", "没有匹配项")}</Text>}
          renderItem={(entry: { value: string; title: string }) => {
            // 弹层开着时重绘也要跟上行内容(原生每帧重新调用 `render_row`)。
            const built = computed(() => custom(entry.value));
            return (
              <If
                when={built()}
                else={<Text style={{ flexShrink: 1, numberOfLines: 1, fontSize: 14, lineHeight: 20, color: colors().surface_foreground }}>{entry.title}</Text>}
              >
                <View style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
                  <Kids of={() => (built() ? [built()!] : [])} ink={popupInk} />
                </View>
              </If>
            );
          }}
        />
      </If>
      </View>
    </View>
  );
}

// ---- 注册：gpui-component。

const shared = (kind: "Select" | "Combobox"): Record<string, Method> => ({
  ...refuse(kind, "disabled"),
  disabled: flag(kind, "disabled"),
  placeholder: string(kind, "placeholder"),
  menu_width: pixels(kind, "menu_width"),
});

const select = component("component.Select", {
  draw: (props) => <SelectView {...props} kind="Select" />,
  methods: { ...shared("Select"), accessibility_label: string("Select", "accessibility_label") },
});
const combobox = component("component.Combobox", {
  draw: (props) => <SelectView {...props} kind="Combobox" />,
  methods: { ...shared("Combobox"), search_placeholder: string("Combobox", "search_placeholder"), searchable: flag("Combobox", "searchable") },
});

const construct = (create: typeof select, id: unknown, rows: unknown, extra: Record<string, unknown>, message: string) => {
  if (typeof rows !== "function") throw new TypeError(message);
  const element = create(nonEmpty(elementId(id), message));
  element.node.props.rows = rows;
  for (const [name, value] of Object.entries(extra)) {
    if (typeof value !== "function") throw new TypeError(message);
    if (name === "render_row") element.node.props.render_row = value;
    else element.node.on[name] = value as never;
  }
  return element;
};

provide("gpui-component", {
  Select: {
    new: (id: unknown, rows: unknown, render_row: unknown, on_select: unknown) =>
      construct(select, id, rows, { render_row, on_select }, "Select(id, rows, render_row, on_select) expects a non-empty id and three functions"),
  },
  Combobox: {
    new: (id: unknown, rows: unknown, on_change: unknown, on_confirm: unknown) =>
      construct(combobox, id, rows, { on_change, on_confirm }, "Combobox(id, rows, on_change, on_confirm) expects a non-empty id and three functions"),
  },
});

// ---- gpui-base：不画任何东西，只有组合框语义与按键。

function BaseRootView(props: DrawProps & { kind: "Select" | "Combobox" }) {
  const node = () => props.node();
  const p = () => node().props;
  const emit = (event: "on_open_change" | "on_confirm" | "on_dismiss", ...args: unknown[]) => {
    const handler = node().on[event];
    if (handler) call(node(), `${props.kind}.${event}`, handler, ...args);
  };
  const focusContent = () => (p().content_focus_handle as FocusHandle | undefined)?.focus();
  const keys = (e: { key: string }) => {
    (props.frame.events.onKeyDown as ((e: unknown) => void) | undefined)?.(e);
    if (p().disabled === true) return;
    const open = p().open === true;
    if (e.key === "ArrowUp" || e.key === "ArrowDown") {
      if (!open) emit("on_open_change", true);
      focusContent();
    } else if (e.key === "Enter") {
      if (open) emit("on_confirm");
      else emit("on_open_change", true);
      focusContent();
    } else if (e.key === "Escape" && open) {
      emit("on_dismiss");
      emit("on_open_change", false);
      (p().track_focus as FocusHandle | undefined)?.focus();
    }
  };
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      role="combobox"
      accessibilityLabel={p().accessibility_label as string | undefined}
      accessibilityState={{ expanded: p().open === true, disabled: p().disabled === true }}
      captureKeys={p().open === true ? ["up", "down", "escape"] : ["up", "down"]}
      onKeyDown={keys}
      style={props.frame.style}
    >
      <Kids of={() => node().kids} ink={props.ink} />
    </View>
  );
}

const baseSelect = component("base.Select", { draw: (props) => <BaseRootView {...props} kind="Select" />, methods: { on_confirm: on("Select", "on_confirm"), on_dismiss: on("Select", "on_dismiss") } });
const baseCombobox = component("base.Combobox", { draw: (props) => <BaseRootView {...props} kind="Combobox" />, methods: { on_confirm: on("Combobox", "on_confirm"), on_dismiss: on("Combobox", "on_dismiss") } });

provide("gpui-base", {
  Select: { new: (id: unknown) => baseSelect(elementId(id)) },
  Combobox: { new: (id: unknown) => baseCombobox(elementId(id)) },
});
