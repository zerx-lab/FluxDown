// 浮层宿主：对话框栈、抽屉、toast，画在根视图之上。
import { type Accessor, type JSX, Scroll, Text, View, type ViewStyle, windowSize } from "nsh";
import { Dialog as BaseDialog } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../ui";
import type { Style } from "../style";
import { colors } from "../theme";
import { frames } from "../view";
import { type Dialog, dialogs, dropToast, type Sheet, sheet, type Toast, toasts, windowLayers } from "../window";
import { textStyle } from "./text";
import { ViewRoot } from "./view_root";

const FILL: ViewStyle = { position: "absolute", top: 0, left: 0, right: 0, bottom: 0 };
const SHADE = "#00000066";

const panel = (): ViewStyle => ({
  backgroundColor: colors().background,
  borderWidth: 1,
  borderColor: colors().border,
  borderRadius: uiTheme().radius.lg,
  boxShadow: "0 16px 48px #00000040",
});

function closeDialog(dialog: Dialog): void {
  dialog.view.release();
  dialogs.update((list) => list.filter((d) => d !== dialog));
}

/** `nsh/base` 的 Dialog 圈定焦点、关闭后归还（原生 `focus_trap` / `restore_focus`）。 */
function DialogLayer(props: { dialog: Dialog; ink: Accessor<Style> }) {
  const dialog = props.dialog;
  return (
    <BaseDialog
      open
      animation="fade"
      autoFocus={false}
      testID="gpui-dialog"
      accessibilityLabel="Dialog"
      backdropTestID="gpui-dialog-backdrop"
      // 只有最上层画遮罩。
      backdropStyle={{ backgroundColor: dialogs().at(-1) === dialog ? SHADE : "#00000000" }}
      closeOnEscape={dialog.escape_dismissable}
      closeOnBackdropPress={dialog.backdrop_dismissable}
      onOpenChange={({ open }) => {
        if (!open) closeDialog(dialog);
      }}
      // 随内容定宽；超出窗口时横向、纵向都可滚。高度上限写像素：NSH 0.12 的 Dialog 里百分比 `maxHeight` 不起作用。
      style={{ ...panel(), margin: "auto", flexDirection: "column", maxWidth: "95%", maxHeight: Math.round(windowSize().height * 0.95), padding: 16, overflow: "hidden" }}
    >
      <Scroll style={{ flexShrink: 1, minHeight: 0, maxWidth: "100%" }}>
        <Scroll horizontal style={{ flexShrink: 0 }}>
          <ViewRoot entity={dialog.view} ink={props.ink} also={frames} />
        </Scroll>
      </Scroll>
    </BaseDialog>
  );
}

const SHEET_PLACEMENT: Record<Sheet["placement"], ViewStyle> = {
  left: { top: 0, bottom: 0, left: 0, width: 360, maxWidth: "90%" },
  right: { top: 0, bottom: 0, right: 0, width: 360, maxWidth: "90%" },
  top: { top: 0, left: 0, right: 0, height: 280, maxHeight: "90%" },
  bottom: { bottom: 0, left: 0, right: 0, height: 280, maxHeight: "90%" },
};

function SheetLayer(props: { sheet: Sheet; ink: Accessor<Style> }) {
  const close = () => {
    props.sheet.view.release();
    sheet.set(null);
  };
  return (
    <BaseDialog
      open
      animation="fade"
      autoFocus={false}
      testID="gpui-sheet"
      accessibilityLabel="Sheet"
      backdropTestID="gpui-sheet-backdrop"
      backdropStyle={{ backgroundColor: SHADE }}
      onOpenChange={({ open }) => {
        if (!open) close();
      }}
      style={{ ...panel(), borderRadius: 0, position: "absolute", flexDirection: "column", padding: 16, ...SHEET_PLACEMENT[props.sheet.placement] }}
    >
      <ViewRoot entity={props.sheet.view} ink={props.ink} also={frames} fill />
    </BaseDialog>
  );
}

function ToastCard(props: { toast: Accessor<Toast>; ink: Accessor<Style> }) {
  const tone = () => {
    const level = props.toast().level;
    const tint = uiTheme().color;
    return level === "error" ? colors().destructive : level === "success" ? tint.success : level === "warning" ? tint.warning : tint.info;
  };
  return (
    <View
      testID="gpui-toast"
      role="alert"
      accessibilityLabel={props.toast().title}
      onPress={() => {
        const toast = props.toast();
        toast.on_press?.();
        dropToast(toast.id);
      }}
      style={{ ...panel(), flexDirection: "row", columnGap: 8, padding: 10, width: 320, maxWidth: "100%", flexShrink: 0 }}
    >
      <View style={{ width: 3, borderRadius: 2, backgroundColor: tone() }} />
      <View style={{ flexDirection: "column", flexShrink: 1, minWidth: 0, rowGap: 2 }}>
        <Text style={textStyle({ ...props.ink(), fontSize: 13, lineHeight: 18, fontWeight: 600, color: colors().foreground }) as ViewStyle}>
          {props.toast().title}
        </Text>
        <If when={props.toast().description}>
          {(description) => (
            <Text style={textStyle({ ...props.ink(), fontSize: 12, lineHeight: 16, color: withAlpha(colors().foreground, 0.7) }) as ViewStyle}>
              {description()}
            </Text>
          )}
        </If>
      </View>
    </View>
  );
}

export function Overlays(props: { ink: Accessor<Style> }) {
  return (
    <>
      <Each of={sheet() ? [sheet()!] : []}>{(open: Accessor<Sheet>) => <SheetLayer sheet={open()} ink={props.ink} />}</Each>
      <Each of={dialogs()} key={(d: Dialog) => d.id}>
        {(dialog: Accessor<Dialog>) => <DialogLayer dialog={dialog()} ink={props.ink} />}
      </Each>
      <If when={toasts().length > 0}>
        <View style={{ position: "absolute", right: 12, bottom: 12, flexDirection: "column", alignItems: "flex-end", rowGap: 8, pointerEvents: "box-none" }}>
          <Each of={toasts()} key={(t: Toast) => t.id}>
            {(toast: Accessor<Toast>) => <ToastCard toast={toast} ink={props.ink} />}
          </Each>
        </View>
      </If>
      <Each of={windowLayers()}>{(layer: Accessor<() => JSX.Element>) => layer()()}</Each>
    </>
  );
}
