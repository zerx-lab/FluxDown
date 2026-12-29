// `Diff` 与 `DiffState`：画在 `nsh/base` 的 DiffView 上。
import { Image, signal, Text, View } from "nsh";
import { Button as BaseButton, type DiffFile, type DiffSeparator, DiffView, type DiffViewRef } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import { resolveAsset } from "../../assets";
import { colors } from "../../theme";
import { component, type DrawProps, type Method, provide } from "../registry";
import { boolean, factory, focusRing, mutable, noChildren, oneOf, prop, refuse, RetainedState, stateOf, string, words } from "./common";
import { type Patch, parsePatch } from "./patch";

export class DiffState extends RetainedState {
  readonly patch: Patch;
  constructor(
    readonly text: string,
    readonly mode: "unified" | "split",
  ) {
    super("DiffState");
    this.patch = parsePatch(text);
  }
}

const createState = factory((patch: unknown, mode?: unknown) => {
  mutable("DiffState.new(...)");
  return new DiffState(
    string(patch, "DiffState(patch)"),
    mode === undefined ? "unified" : oneOf(mode, ["unified", "split"] as const, "DiffState mode expects unified or split"),
  );
});

/** gpui 主题的等宽字号与行高(13 × 1.6)。 */
const FONT = 13;
const ROW = 21;

/** 文件头:按下折叠 / 展开这个文件。原生视图给多文件 patch 的文件头只留一行高。 */
function FileHeader(props: { file: Pick<DiffFile, "path" | "oldPath" | "added" | "deleted" | "status">; height: number; collapsed: boolean; onToggle: () => void }) {
  const stats = () => ({ fontSize: 12, lineHeight: 16, color: colors().muted_foreground });
  const status = () => {
    switch (props.file.status) {
      case "added":
        return words("Added file", "新增文件");
      case "deleted":
        return words("Deleted file", "已删除文件");
      case "renamed":
        return words("Renamed", "已重命名");
      case "copied":
        return words("Copied", "已复制");
      default:
        return null;
    }
  };
  const label = () =>
    props.collapsed ? words(`Expand ${props.file.path}`, `展开 ${props.file.path}`) : words(`Collapse ${props.file.path}`, `收起 ${props.file.path}`);
  return (
    <BaseButton
      accessibilityLabel={label()}
      accessibilityState={{ expanded: !props.collapsed }}
      onPress={props.onToggle}
      style={{
        flexDirection: "row",
        alignItems: "center",
        columnGap: 4,
        paddingLeft: 4,
        paddingRight: 12,
        height: props.height,
        flexShrink: 0,
        borderBottomWidth: 1,
        borderColor: colors().border,
      }}
      focusStyle={focusRing()}
    >
      <View style={{ width: 20, height: 20, flexShrink: 0, alignItems: "center", justifyContent: "center" }}>
        <Image
          src={resolveAsset(`icons/${props.collapsed ? "chevron-right" : "chevron-down"}.svg`)}
          accessibilityElementsHidden
          style={{ width: 12, height: 12, tintColor: colors().foreground }}
        />
      </View>
      <View style={{ flexDirection: "row", alignItems: "center", columnGap: 8, flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
        <Text style={{ numberOfLines: 1, textOverflow: "ellipsis-middle", flexGrow: 1, flexShrink: 1, minWidth: 0, fontSize: 14, lineHeight: 20, fontWeight: "500", color: colors().foreground }}>
          {props.file.oldPath && props.file.oldPath !== props.file.path ? `${props.file.oldPath} → ${props.file.path}` : props.file.path}
        </Text>
        <Text style={stats()}>{`+${props.file.added} −${props.file.deleted}`}</Text>
        <If when={status()}>
          <Text style={stats()}>{status()}</Text>
        </If>
      </View>
    </BaseButton>
  );
}

function DiffViewNode(props: DrawProps) {
  const state = () => props.node().props.state as DiffState;
  // 单文件的文件头由本组件画,折叠状态也在这里;多文件交给原生视图。
  const collapsed = signal(false);
  let ref: DiffViewRef | undefined;
  const on = (name: string, fallback: boolean) => (props.node().props[name] as boolean | undefined) ?? fallback;
  const indicators = () => {
    const value = (props.node().props.change_indicator as "signs" | "bars" | "none" | undefined) ?? "signs";
    return value === "signs" ? "classic" : value;
  };
  const separator = (value: DiffSeparator) => {
    const mode = () => (props.node().props.hunk_separator as string | undefined) ?? "metadata";
    const hunk = () => state().patch.hunks[value.gap];
    const text = () => {
      if (mode() === "metadata") return hunk()?.header ?? value.header ?? "";
      const hidden = hunk()?.hidden ?? value.lines;
      return words(`${hidden} lines not in patch`, `patch 中未包含 ${hidden} 行`);
    };
    const fill = () => withAlpha(colors().muted, 0.35);
    return (
      <If when={mode() !== "simple"} else={<View style={{ height: 4, width: "100%", backgroundColor: fill() }} />}>
        <If when={mode() === "metadata" || (hunk()?.hidden ?? value.lines) > 0}>
          {/* 分隔行也只有一行高。 */}
          <View style={{ width: "100%", height: ROW, justifyContent: "center", paddingLeft: 12, paddingRight: 12, backgroundColor: fill() }}>
            <Text style={{ numberOfLines: 1, fontSize: 12, lineHeight: 16, color: colors().muted_foreground }}>{text()}</Text>
          </View>
        </If>
      </If>
    );
  };
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      style={{
        width: "100%",
        flexDirection: "column",
        flexShrink: 1,
        minHeight: 0,
        overflow: "hidden",
        borderWidth: 1,
        borderColor: colors().border,
        backgroundColor: colors().background,
        ...props.frame.style,
      }}
    >
      <If when={on("header_visible", true) && state().patch.single}>
        <FileHeader file={state().patch.single!} height={32} collapsed={collapsed()} onToggle={() => collapsed.set(!collapsed())} />
      </If>
      <If when={!(state().patch.single && collapsed())}>
        <DiffView
          ref={(view: DiffViewRef) => (ref = view)}
          patch={state().text}
          layout={state().mode}
          lineNumbers={on("line_number", true)}
          highlighting={on("syntax_highlight", true)}
          background={on("change_background", true)}
          softWrap={on("soft_wrap", false)}
          indicators={indicators()}
          fontSize={FONT}
          lineHeight={ROW}
          renderFileHeader={
            state().patch.single
              ? undefined
              : (file: DiffFile) =>
                  on("header_visible", true) ? (
                    <FileHeader file={file} height={ROW} collapsed={file.collapsed} onToggle={() => ref?.toggleFile(file.path)} />
                  ) : (
                    <View />
                  )
          }
          renderSeparator={separator}
          style={{ flexGrow: 1, flexShrink: 1, minHeight: 0, alignSelf: "stretch" }}
        />
      </If>
    </View>
  );
}

const flag = (name: string): Method => prop(name, (v) => boolean(v, `Diff.${name}`));
const choice = (name: string, allowed: readonly string[]): Method =>
  prop(name, (v) => oneOf(v, allowed, `Diff.${name} expects one of ${allowed.join(", ")}`));

const diff = component("component.Diff", {
  draw: DiffViewNode,
  methods: {
    ...refuse("Diff"),
    child: noChildren("Diff does not accept children"),
    line_number: flag("line_number"),
    syntax_highlight: flag("syntax_highlight"),
    header_visible: flag("header_visible"),
    change_background: flag("change_background"),
    soft_wrap: flag("soft_wrap"),
    hunk_separator: choice("hunk_separator", ["metadata", "line_info", "simple"]),
    change_indicator: choice("change_indicator", ["signs", "bars", "none"]),
  },
});

provide("gpui-component", {
  DiffState: createState,
  Diff: {
    new: (state: unknown) => {
      const element = diff();
      element.node.props.state = stateOf(state, DiffState, "Diff.new(state)");
      return element;
    },
  },
});
