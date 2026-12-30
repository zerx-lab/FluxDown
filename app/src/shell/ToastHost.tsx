// 短提示的显示与计时。面板打开时先等着，免得被盖住或挡住面板的按钮。
import type { JSX } from "nsh";
import { effect, safeArea, screenReaderEnabled } from "nsh";
import { dockInset, isSheetOpen, keyboardHeight, Toast } from "../ui";
import { sheetShown } from "./sheets";
import { activeTab, isCovered, isSplit, rootOf, topOf } from "./stacks";
import { currentToast, dismissToast } from "./toast";
import { appVisible } from "./visibility";

const SHOWN_MS = 3000;
/** 读屏读完一句再移过去按按钮，需要更久。 */
const SHOWN_WITH_READER_MS = 10_000;
/** 与下面内容的距离。 */
const GAP = 12;

export function ToastHost(props: { aboveDock: boolean }): JSX.Element {
  const visible = () => (!sheetShown() && !isSheetOpen() && appVisible() ? currentToast() : null);
  effect(() => {
    if (visible() === null) return;
    const timer = setTimeout(dismissToast, screenReaderEnabled() ? SHOWN_WITH_READER_MS : SHOWN_MS);
    return () => clearTimeout(timer);
  });
  /** 让开页面底部的操作区、键盘与底部栏。 */
  const bottomInset = () => {
    const tab = activeTab();
    const footer = Math.max(topOf(tab).footer(), isSplit(tab) && !isCovered(tab) ? rootOf(tab).footer() : 0);
    const keyboard = keyboardHeight();
    if (footer > 0) return keyboard + footer + GAP;
    if (keyboard > 0) return keyboard + GAP;
    return props.aboveDock ? dockInset() : safeArea().bottom + GAP;
  };
  return <Toast toast={visible()} onDismiss={dismissToast} bottomInset={bottomInset()} />;
}
