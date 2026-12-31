// 声明式 Dialog / AlertDialog / Sheet：触发按钮 + `nsh/base` Dialog（焦点圈定、Escape、焦点归还由它负责）。
// 外观与 `render/overlays.tsx` 的命令式对话框一致。
import { keymap, Scroll, signal, Text, View, type ViewStyle, windowSize } from "nsh";
import { Dialog as BaseDialog } from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import type { Element } from "../../element";
import { Slot } from "../../render/draw";
import { call } from "../../render/events";
import type { Style } from "../../style";
import { colors } from "../../theme";
import { component, type DrawProps, elementId, type Method, provide } from "../registry";
import { Broken, Face, flag, noChildren, nonEmpty, on, oneOf, refuse, words } from "./common";

type Kind = "Dialog" | "AlertDialog" | "Sheet";

const SHADE = "#00000066";
const panel = (): ViewStyle => ({
  backgroundColor: colors().background,
  borderWidth: 1,
  borderColor: colors().border,
  borderRadius: uiTheme().radius.lg,
  boxShadow: "0 16px 48px #00000040",
});
const ink = (): Style => ({ color: colors().foreground, fontSize: 14, lineHeight: 20 });

const SHEET: Record<string, ViewStyle> = {
  left: { top: 0, bottom: 0, left: 0, width: 360, maxWidth: "90%" },
  right: { top: 0, bottom: 0, right: 0, width: 360, maxWidth: "90%" },
  top: { top: 0, left: 0, right: 0, height: 280, maxHeight: "90%" },
  bottom: { bottom: 0, left: 0, right: 0, height: 280, maxHeight: "90%" },
};

function EffectView(props: DrawProps & { kind: Kind }) {
  const node = () => props.node();
  const p = () => node().props;
  const kind = props.kind;
  const open = signal(false);
  const emit = (event: "on_ok" | "on_cancel" | "on_close") => {
    const handler = node().on[event];
    if (handler) call(node(), `${kind}.${event}`, handler);
  };
  const finish = (event: "on_ok" | "on_cancel" | null) => {
    if (!open()) return;
    if (event) emit(event);
    open.set(false);
    emit("on_close");
  };
  const content = () => node().slots.content;
  const invalid = () => kind !== "AlertDialog" && content()?.length !== 1;
  const title = () => p().title as string | undefined;

  const Heading = () => (
    <View style={{ flexDirection: "row", alignItems: "flex-start", columnGap: 8, flexShrink: 0 }}>
      <Text style={{ flexGrow: 1, flexShrink: 1, minWidth: 0, fontSize: 16, lineHeight: 22, fontWeight: 600, color: colors().foreground }}>
        {title() ?? ""}
      </Text>
      <If when={kind !== "AlertDialog"}>
        <Face
          ink={ink}
          variant="ghost"
          size="small"
          icon="x"
          testID={`${node().key}:close`}
          accessibilityLabel={words("Close", "关闭")}
          onPress={() => finish(kind === "Dialog" ? "on_cancel" : null)}
        />
      </If>
    </View>
  );

  return (
    <View {...props.frame.events} style={{ flexDirection: "row", flexShrink: 1, minWidth: 0, ...props.frame.style }}>
      <If when={!invalid()} else={<Broken ink={props.ink} message="Dialog and Sheet require exactly one content(element) named slot" />}>
        <Face ink={props.ink} testID={node().key ?? undefined} label={p().label as string} onPress={() => open.set(true)} />
      </If>
      <BaseDialog
        open={open()}
        animation="fade"
        autoFocus={false}
        testID={`${node().key}:popup`}
        role={kind === "AlertDialog" ? "alertdialog" : "dialog"}
        accessibilityLabel={title() ?? (p().label as string)}
        accessibilityDescription={p().description as string | undefined}
        backdropStyle={{ backgroundColor: SHADE }}
        backdropTestID={`${node().key}:backdrop`}
        closeOnBackdropPress={kind !== "AlertDialog"}
        onOpenChange={({ open: next }) => {
          if (!next) finish(kind === "Sheet" ? null : "on_cancel");
        }}
        style={
          kind === "Sheet"
            ? { ...panel(), borderRadius: 0, position: "absolute", flexDirection: "column", padding: 16, rowGap: 12, ...SHEET[(p().placement as string | undefined) ?? "right"] }
            : { ...panel(), margin: "auto", flexDirection: "column", width: 420, maxWidth: "90%", maxHeight: Math.round(windowSize().height * 0.9), padding: 16, rowGap: 12, overflow: "hidden" }
        }
      >
        <If when={open()}>
          <EnterConfirms enabled={kind !== "Sheet"} confirm={() => finish("on_ok")} />
          <If when={title() !== undefined || kind !== "AlertDialog"}>
            <Heading />
          </If>
          <If when={p().description}>
            {(description) => <Text style={{ fontSize: 14, lineHeight: 20, color: colors().muted_foreground }}>{description() as string}</Text>}
          </If>
          <If when={kind !== "AlertDialog" && content()?.length === 1}>
            <Scroll style={{ flexShrink: 1, flexGrow: kind === "Sheet" ? 1 : 0, minHeight: 0 }} contentStyle={{ flexDirection: "column" }}>
              <Slot node={node} name="content" ink={ink} />
            </Scroll>
          </If>
          <If when={kind === "AlertDialog"}>
            <View style={{ flexDirection: "row", justifyContent: "flex-end", flexWrap: "wrap", columnGap: 8, rowGap: 8 }}>
              <If when={p().show_cancel === true}>
                <Face ink={ink} testID={`${node().key}:cancel`} label={words("Cancel", "取消")} onPress={() => finish("on_cancel")} />
              </If>
              <Face ink={ink} testID={`${node().key}:ok`} variant="primary" label={words("OK", "确定")} onPress={() => finish("on_ok")} />
            </View>
          </If>
        </If>
      </BaseDialog>
    </View>
  );
}

/** 对话框打开期间 Enter 确认（聚焦的按钮优先）；绑定随组件卸载解除。 */
function EnterConfirms(props: { enabled: boolean; confirm: () => void }) {
  if (props.enabled) keymap.bind("enter", () => props.confirm());
  return <></>;
}

const effect = (kind: Kind, methods: Record<string, Method>) => {
  const make = component(`component.${kind}`, {
    draw: (props) => <EffectView {...props} kind={kind} />,
    methods: {
      ...refuse(kind),
      child: noChildren("window effect triggers do not accept children"),
      title: function (this: Element, value: unknown) {
        this.node.props.title = nonEmpty(value, `title(text) expects non-empty text`);
        return this;
      } as Method,
      ...methods,
    },
  });
  return {
    new: (id: unknown, label: unknown, on_effect_error: unknown) => {
      const message = `${kind}(id, label, on_effect_error) expects two non-empty strings and a callback`;
      if (typeof on_effect_error !== "function") throw new TypeError(message);
      const element = make(nonEmpty(elementId(id), message));
      element.node.props.label = nonEmpty(label, message);
      return element;
    },
  };
};

const events = (kind: Kind, ...names: string[]) => Object.fromEntries(names.map((name) => [name, on(kind, name)]));

provide("gpui-component", {
  Dialog: effect("Dialog", events("Dialog", "on_ok", "on_cancel", "on_close")),
  AlertDialog: effect("AlertDialog", {
    ...events("AlertDialog", "on_ok", "on_cancel", "on_close"),
    description: function (this: Element, value: unknown) {
      this.node.props.description = nonEmpty(value, "description(text) expects non-empty text");
      return this;
    } as Method,
    show_cancel: flag("AlertDialog", "show_cancel"),
    content: noChildren("AlertDialog does not accept content(element); use title and description"),
  }),
  Sheet: effect("Sheet", {
    ...events("Sheet", "on_close"),
    placement: oneOf("Sheet", "placement", ["top", "right", "bottom", "left"]),
  }),
});
