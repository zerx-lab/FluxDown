// iOS 的排序把手。系统菜单按钮按住就弹出菜单，按稳了再拖会被它抢走；操作表只在点按后出现，按住多久都能接着拖。
import type { JSX } from "nsh";
import { cleanup, untracked } from "nsh";
import { AlertDialog } from "nsh/base";
import { IconButton } from "../Button";
import type { ReorderHandleProps } from "../ReorderList";
import { uiStrings } from "../strings";
import { runEntry } from "./menus";

const CANCEL = "cancel";

export function SystemReorderHandle(props: ReorderHandleProps): JSX.Element {
  let gone = false;
  cleanup(() => {
    gone = true;
  });
  const ask = async () => {
    const { action } = await AlertDialog.show({
      title: props.name,
      presentation: "actionSheet",
      actions: [...props.items.map(({ id, label }) => ({ id, label })), { id: CANCEL, label: uiStrings().cancel, role: "cancel" }],
    });
    // 操作表开着时这一项可能已经移走；还在时按它现在的位置移动。
    if (action && !gone) untracked(() => runEntry(props.items, action));
  };
  return <IconButton icon="grip-vertical" tone="muted" label={props.label} onPress={() => void ask()} />;
}
