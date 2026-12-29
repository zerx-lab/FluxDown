// `Editor` 与 `EditorState`：代码编辑与高亮交给 `nsh/base` 的 Editor。
// 原生读取是异步的，脚本的同步读取来自这里随编辑事件维护的文本与选区。
import { effect, signal, type Signal, untracked, View, type ViewStyle } from "nsh";
import { Editor as BaseEditor, type EditorPosition, type EditorRef, type EditorSelection } from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import { colors } from "../../theme";
import { component, type DrawProps, provide } from "../registry";
import { boolean, factory, focusRing, mutable, noChildren, nonEmpty, oneOf, prop, refuse, RetainedState, stateOf, string } from "./common";

interface Range {
  start: number;
  end: number;
}

const toPosition = (text: string, offset: number): EditorPosition => {
  const before = text.slice(0, offset).split("\n");
  return { line: before.length - 1, column: before[before.length - 1]!.length };
};

function toOffset(text: string, position: EditorPosition): number {
  let offset = 0;
  for (let line = 0; line < position.line; line++) offset = text.indexOf("\n", offset) + 1 || text.length;
  return Math.min(text.length, offset + position.column);
}

/** UTF-16 偏移必须落在文本内，且不能劈开代理对。 */
function offsetAt(text: string, value: unknown): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value < 0 || value > text.length)
    throw new TypeError("token range is outside the document or empty");
  const code = text.charCodeAt(value);
  if (code >= 0xdc00 && code <= 0xdfff) throw new TypeError("token range splits a Unicode grapheme");
  return value;
}

export class EditorState extends RetainedState {
  readonly text: Signal<string>;
  readonly softWrap = signal(true);
  readonly tab = signal({ size: 2, hard: false });
  selection: Range = { start: 0, end: 0 };
  /** 脚本写入的选区，等编辑器拿到新文本后应用。 */
  readonly reveal = signal(0);

  constructor(
    value: string,
    readonly language: "rust" | "json" | null,
  ) {
    super("EditorState");
    this.text = signal(value);
  }

  value(): string {
    this.live();
    return this.text();
  }
  selected_range(): Range {
    this.live();
    return { ...this.selection };
  }
  set_selected_range(range: unknown): void {
    this.writable("set_selected_range(...)");
    const text = untracked(this.text);
    const value = (range ?? {}) as Partial<Range>;
    const start = offsetAt(text, value.start);
    const end = offsetAt(text, value.end);
    if (start > end) throw new TypeError("token range is outside the document or empty");
    this.selection = { start, end };
    this.reveal.set(untracked(this.reveal) + 1);
  }
  /** 替换选区（无选区时在光标处插入），光标落在新文本末尾。 */
  replace(value: unknown): void {
    this.writable("replace(...)");
    const insert = string(value, "EditorState.replace(text)");
    const text = untracked(this.text);
    const { start, end } = this.selection;
    this.text.set(text.slice(0, start) + insert + text.slice(end));
    this.selection = { start: start + insert.length, end: start + insert.length };
    this.reveal.set(untracked(this.reveal) + 1);
  }
  set_soft_wrap(wrap: unknown): void {
    this.writable("set_soft_wrap(...)");
    this.softWrap.set(boolean(wrap, "set_soft_wrap(wrap)"));
  }
  set_tab_size(size: unknown, hard?: unknown): void {
    this.writable("set_tab_size(...)");
    if (typeof size !== "number" || (hard !== undefined && hard !== null && typeof hard !== "boolean"))
      throw new TypeError("set_tab_size expects (tab_size: number, hard_tabs?: boolean)");
    if (!Number.isInteger(size) || size < 1 || size > 16)
      throw new TypeError(`set_tab_size tab_size must be a whole number from 1 to 16, got ${size}`);
    this.tab.set({ size, hard: hard === true });
  }
}

const createState = factory((value: unknown, language?: unknown) => {
  mutable("EditorState.new(...)");
  return new EditorState(
    string(value, "EditorState(initial_value)"),
    language === undefined ? null : oneOf(language, ["rust", "json"] as const, "EditorState language expects rust or json"),
  );
});

/** gpui 默认主题的注释颜色;原生编辑器的内置配色改不了,只能按范围盖上去。 */
const COMMENT = { light: "#007fff", dark: "#9D9D9D" };

/** Rust 的行注释与块注释范围(字符串里的 `//` 不算)。 */
function comments(text: string): { start: EditorPosition; end: EditorPosition }[] {
  const found: { start: EditorPosition; end: EditorPosition }[] = [];
  for (const match of text.matchAll(/"(?:\\.|[^"\\])*"|\/\/[^\n]*|\/\*[\s\S]*?(?:\*\/|$)/g))
    if (match[0][0] === "/") found.push({ start: toPosition(text, match.index), end: toPosition(text, match.index + match[0].length) });
  return found;
}

function EditorView(props: DrawProps) {
  const state = () => props.node().props.state as EditorState;
  const p = () => props.node().props;
  const disabled = () => p().disabled === true;
  const bordered = () => p().bordered !== false && p().appearance !== false;
  let ref: EditorRef | undefined;
  const comment = () => ({ color: COMMENT[uiTheme().dark ? "dark" : "light"], fontStyle: "normal" }) as ViewStyle;
  const view = (
    <BaseEditor
      ref={(editor: EditorRef) => (ref = editor)}
      value={state().text()}
      language={state().language}
      decorations={state().language === "rust" ? comments(state().text()).map((range) => ({ range, style: comment() })) : []}
      styles={{
        activeLine: { backgroundColor: colors().muted },
        lineNumber: { color: colors().muted_foreground },
        activeLineNumber: { color: colors().foreground },
      }}
      readOnly={p().readonly === true || disabled()}
      lineNumbers
      softWrap={state().softWrap()}
      tabSize={state().tab().size}
      hardTabs={state().tab().hard}
      accessibilityLabel={(p().aria_label as string | undefined) ?? "Code editor"}
      onChange={({ value }: { value: string }) => state().text.set(value)}
      onSelectionChange={({ selections }: { selections: EditorSelection[] }) => {
        const primary = selections[selections.length - 1];
        if (!primary) return;
        const text = untracked(state().text);
        const a = toOffset(text, primary.anchor);
        const b = toOffset(text, primary.head);
        state().selection = { start: Math.min(a, b), end: Math.max(a, b) };
      }}
      fontSize={13}
      lineHeight={20}
      style={{ flexGrow: 1, flexShrink: 1, minHeight: 0, alignSelf: "stretch" }}
    />
  );
  // 建在编辑器之后：文本绑定先应用，选区按新文本落位。
  effect(() => {
    const current = state();
    if (current.reveal() === 0) return;
    untracked(() => {
      const text = current.text();
      ref?.setSelections([{ anchor: toPosition(text, current.selection.start), head: toPosition(text, current.selection.end) }]);
    });
  });
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      accessibilityState={{ disabled: disabled() }}
      style={{
        width: "100%",
        flexDirection: "column",
        minHeight: 60,
        flexShrink: 1,
        overflow: "hidden",
        paddingTop: 8,
        paddingBottom: 8,
        ...(p().appearance !== false ? { backgroundColor: colors().background, borderRadius: uiTheme().radius.md } : null),
        ...(bordered() ? { borderWidth: 1, borderColor: colors().input } : null),
        ...(disabled() ? { opacity: 0.5, pointerEvents: "none" } : null),
        ...props.frame.style,
      }}
      focusStyle={{ ...focusRing(), ...props.frame.focusStyle }}
    >
      {view}
    </View>
  );
}

const flag = (name: string) => prop(name, (v) => boolean(v, `Editor.${name}`));

const editor = component("component.Editor", {
  draw: EditorView,
  methods: {
    ...refuse("Editor", "disabled"),
    child: noChildren("Editor does not accept children"),
    disabled: flag("disabled"),
    appearance: flag("appearance"),
    bordered: flag("bordered"),
    readonly: flag("readonly"),
    aria_label: prop("aria_label", (v) => nonEmpty(v, "Editor.aria_label expects non-empty text")),
  },
});

provide("gpui-component", {
  EditorState: createState,
  Editor: {
    new: (state: unknown) => {
      const element = editor();
      element.node.props.state = stateOf(state, EditorState, "Editor.new(state)");
      return element;
    },
  },
});
