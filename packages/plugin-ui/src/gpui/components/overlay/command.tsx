// Command / CommandState / CommandItem / CommandGroup / CommandSeparator。
// 过滤、高亮、虚拟化与键盘由 `nsh/base` 的 Command 负责；行的 id 就是 `section:row`。
import { computed, signal, Text, View, type ViewStyle } from "nsh";
import { Command as BaseCommand, type CommandEntry, type CommandItem } from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import type { Element, Node } from "../../element";
import { Slot } from "../../render/draw";
import { call, dispatchAction } from "../../render/events";
import { dispatchFromRoots } from "../../render/view_root";
import { phase } from "../../scope";
import { colors } from "../../theme";
import { component, type DrawProps, type Method, provide } from "../registry";
import { flag, Glyph, nonEmpty, noChildren, on, partName, refuse, typed, words } from "./common";

export class CommandState {
  private released = false;
  /** 查询词留在状态里：视图重建后仍在。 */
  readonly query = signal("");

  static new(): CommandState {
    return new CommandState();
  }
  get alive(): boolean {
    return !this.released;
  }
  release(): boolean {
    if (phase() === "render") throw new Error("CommandState.release() is not allowed during render");
    if (this.released) return false;
    this.released = true;
    return true;
  }
}

/** `CommandState()` 与 `CommandState.new()` 两种写法。 */
const createState = Object.assign(() => new CommandState(), { new: () => new CommandState() });

/** 显式分隔线与无标题段用零宽前缀做分组键，不显示标题。 */
const LOOSE = "\u200b";

interface Model {
  items: CommandItem[];
  rows: Map<string, Node>;
  /** 标题上方画分隔线的分组键。 */
  lines: Set<string>;
}

/** 与 gpui-component 一致的下标：散项在第 0 段，分组依次排在其后。 */
function model(kids: readonly Node[]): Model {
  const out: Model = { items: [], rows: new Map(), lines: new Set() };
  const hasLoose = kids.some((kid) => partName(kid) === "CommandItem");
  let group = 0;
  let row = 0;
  let segment = 0;
  let loose: string | null = null;
  let pending = false;
  const push = (id: string, node: Node, key: string | null) => {
    const p = node.props;
    out.rows.set(id, node);
    out.items.push({
      id,
      label: p.label as string,
      keywords: p.keywords as string[] | undefined,
      group: key,
      disabled: p.disabled === true,
      checked: p.checked === true,
    });
  };
  for (const kid of kids) {
    const name = partName(kid);
    if (name === "CommandSeparator") {
      pending = out.items.length > 0;
    } else if (name === "CommandItem") {
      if (pending) {
        loose = `${LOOSE}${++segment}`;
        out.lines.add(loose);
        pending = false;
      }
      push(`0:${row++}`, kid, loose);
    } else {
      const section = group++ + (hasLoose ? 1 : 0);
      const key = kid.props.label as string;
      if (pending && kid.kids.length) {
        out.lines.add(key);
        pending = false;
      }
      kid.kids.forEach((item, i) => push(`${section}:${i}`, item, key));
      loose = `${LOOSE}${++segment}`;
    }
  }
  return out;
}

function CommandView(props: DrawProps) {
  const node = () => props.node();
  const p = () => node().props;
  const state = () => p().state as CommandState;
  const data = computed(() => model(node().kids));
  // gpui-component 只在高亮发生变化时报告：挂载时的初始高亮不算。
  let highlighted: string | null | undefined;

  const report = (api: "on_select" | "on_confirm", id: string) => {
    const handler = node().on[api];
    if (!handler) return;
    const [section, row] = id.split(":").map(Number);
    call(node(), `Command.${api}`, handler, section, row);
  };

  const rowView = (entry: CommandEntry) => {
    const item = () => data().rows.get(entry.id);
    return (
      <View style={{ flexDirection: "row", alignItems: "center", columnGap: 8, flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
        <View style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
          <If
            when={item()?.slots.content?.length}
            else={<Text style={{ color: colors().surface_foreground, fontSize: 14, lineHeight: 23, numberOfLines: 1 }}>{entry.label}</Text>}
          >
            <Slot node={() => item()!} name="content" ink={props.ink} />
          </If>
        </View>
        <If when={entry.checked}>
          <Glyph name="check" color={colors().surface_foreground} size={12} />
        </If>
      </View>
    );
  };

  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      style={{
        flexDirection: "column",
        width: "100%",
        minWidth: 0,
        overflow: "hidden",
        backgroundColor: colors().surface,
        borderRadius: uiTheme().radius.lg,
        borderWidth: p().bordered === false ? 0 : 1,
        borderColor: colors().border,
        ...props.frame.style,
      }}
    >
      <BaseCommand
        items={data().items}
        query={state().query()}
        onQueryChange={({ query }) => {
          state().query.set(query);
          const handler = node().on.on_query;
          if (handler) call(node(), "Command.on_query", handler, query);
        }}
        searchable={p().searchable !== false}
        filterable={p().filterable !== false}
        separator={false}
        placeholder={(p().placeholder as string | undefined) ?? words("Type a command or search…", "输入命令或搜索…")}
        accessibilityLabel={words("Commands", "命令")}
        searchBarStyle={{ flexDirection: "row", alignItems: "center", columnGap: 6, borderBottomWidth: 1, borderColor: colors().border, paddingLeft: 12, paddingRight: 12 }}
        searchPrefix={<Glyph name="search" color={colors().muted_foreground} size={14} />}
        searchStyle={{ flexGrow: 1, height: 32, fontSize: 14, color: colors().surface_foreground, placeholderColor: colors().muted_foreground }}
        listStyle={{ maxHeight: (p().max_height as number | undefined) ?? 300, padding: 4 }}
        itemClass="flex-row items-center rounded-md px-2 py-1.5 focus:bg-muted disabled:opacity-50"
        renderItem={rowView}
        renderGroup={(group) => (
          <View style={{ flexDirection: "column" }}>
            <If when={data().lines.has(group.heading)}>
              <View style={{ height: 1, marginTop: 4, marginBottom: 4, backgroundColor: colors().border }} />
            </If>
            <If when={!group.heading.startsWith(LOOSE)}>
              <Text style={{ paddingLeft: 8, paddingRight: 8, paddingTop: 6, paddingBottom: 6, fontSize: 12, lineHeight: 19, fontWeight: 500, color: colors().muted_foreground, numberOfLines: 1 }}>
                {group.heading}
              </Text>
            </If>
          </View>
        )}
        header={node().slots.header ? <Slot node={node} name="header" ink={props.ink} /> : undefined}
        footer={node().slots.footer ? <Slot node={node} name="footer" ink={props.ink} /> : undefined}
        empty={<Text style={{ padding: 24, textAlign: "center", fontSize: 14, color: colors().muted_foreground }}>{words("No results found.", "没有匹配结果")}</Text>}
        onHighlightChange={({ highlighted: id }) => {
          if (id === highlighted) return;
          const initial = highlighted === undefined;
          highlighted = id;
          if (!initial && id !== null) report("on_select", id);
        }}
        onSelect={({ id }) => {
          const action = data().rows.get(id)?.props.action as string | undefined;
          if (action !== undefined && dispatchAction(node(), action) === null) dispatchFromRoots(action);
          report("on_confirm", id);
        }}
        onCancel={() => {
          const handler = node().on.on_cancel;
          if (handler) call(node(), "Command.on_cancel", handler);
        }}
      />
    </View>
  );
}

const Nothing = () => <></>;

const item = component("component.CommandItem", {
  draw: Nothing,
  methods: {
    ...refuse("CommandItem", "disabled"),
    disabled: flag("CommandItem", "disabled"),
    checked: flag("CommandItem", "checked"),
    keyword: function (this: Element, value: unknown) {
      const word = nonEmpty(value, "CommandItem.keyword(keyword) expects non-empty text");
      ((this.node.props.keywords ??= []) as string[]).push(word);
      return this;
    } as Method,
    action: function (this: Element, value: unknown) {
      this.node.props.action = nonEmpty(value, "CommandItem.action(action) expects a non-empty action id");
      return this;
    } as Method,
    child: noChildren("CommandItem does not accept children"),
  },
});
const group = component("component.CommandGroup", {
  draw: Nothing,
  methods: { ...refuse("CommandGroup"), child: typed("CommandGroup", "CommandItem") },
});
const separator = component("component.CommandSeparator", {
  draw: Nothing,
  methods: { ...refuse("CommandSeparator"), child: noChildren("CommandSeparator does not accept children") },
});

const maxHeight: Method = function (this: Element, value: unknown) {
  if (typeof value !== "number" || !Number.isFinite(value) || value <= 0) throw new TypeError("Command.max_height expects positive finite pixels");
  this.node.props.max_height = value;
  return this;
} as Method;

const command = component("component.Command", {
  draw: CommandView,
  methods: {
    ...refuse("Command"),
    searchable: flag("Command", "searchable"),
    filterable: flag("Command", "filterable"),
    bordered: flag("Command", "bordered"),
    placeholder: function (this: Element, value: unknown) {
      if (typeof value !== "string") throw new TypeError("Command.placeholder(text) expects a string");
      this.node.props.placeholder = value;
      return this;
    } as Method,
    max_height: maxHeight,
    max_h: maxHeight,
    on_query: on("Command", "on_query"),
    on_select: on("Command", "on_select"),
    on_confirm: on("Command", "on_confirm"),
    on_cancel: on("Command", "on_cancel"),
    child: typed("Command", "CommandItem", "CommandGroup", "CommandSeparator"),
  },
});

const labeled = (create: typeof item, name: string) => (label: unknown) => {
  const element = create();
  element.node.props.label = nonEmpty(label, `${name}(label) expects a non-empty label`);
  return element;
};

provide("gpui-component", {
  CommandState: createState,
  CommandItem: { new: labeled(item, "CommandItem") },
  CommandGroup: { new: labeled(group, "CommandGroup") },
  CommandSeparator: { new: () => separator() },
  Command: {
    new: (state: unknown) => {
      if (!(state instanceof CommandState)) throw new TypeError("Command(state) expects a CommandState");
      if (!state.alive) throw new Error("this CommandState was released");
      const element = command();
      element.node.props.state = state;
      return element;
    },
  },
});
