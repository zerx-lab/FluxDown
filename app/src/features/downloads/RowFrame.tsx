// 列表行共用的外壳：多选、滑动与长按菜单。传输面板与历史的行都套它，手势处处一致。
import type { JSX } from "nsh";
import { cleanup, effect, untracked } from "nsh";
import { t } from "../../i18n";
import type { RowKey } from "../../shared/downloads";
import { session } from "../../store";
import { type ActionEntry, ContextMenu, SelectableRow, SwipeRow } from "../../ui";
import type { Hold } from "./hold";
import type { Picks } from "./picks";
import type { RowActions } from "./rowActions";

export interface RowContext {
  picks: Picks;
  hold: Hold;
}

interface RowFrameProps extends RowContext {
  id: string;
  /** 选中这一行时选中的任务；任务组是它的全部成员。 */
  keys: readonly RowKey[];
  name: string;
  /** 多选时读屏念出的内容。 */
  label: string;
  actions: RowActions;
  surface?: "background" | "card";
  /** 刚完成、即将移走的行不再接受滑动。 */
  fixed?: boolean;
  children: JSX.Element;
}

export function RowFrame(props: RowFrameProps): JSX.Element {
  const hold = untracked(() => props.hold);
  let menuOpen = false;
  const holdMenu = (open: boolean) => {
    if (open === menuOpen) return;
    menuOpen = open;
    hold("menu", open);
  };
  // 菜单开着时这一行可能离开列表，或被列表拿去显示别的任务，都等不到菜单关闭的通知。
  effect(() => {
    void props.id;
    cleanup(() => holdMenu(false));
  });
  const selecting = () => props.picks.active();
  const toggle = () => props.actions.toggle;
  const menu = (): readonly ActionEntry[] => [
    { id: "select", label: t("selectTasks"), icon: "square-check", onSelect: () => props.picks.set(props.keys, true) },
    "divider",
    ...props.actions.menu(),
  ];
  const leading = () => {
    const action = toggle();
    return action === null ? undefined : { label: action.label, icon: action.icon, onTrigger: () => void action.run() };
  };
  return (
    <SelectableRow
      selecting={selecting()}
      selected={props.picks.has(props.keys)}
      onSelect={(on) => props.picks.set(props.keys, on)}
      accessibilityLabel={props.label}
      margin={props.surface === "card" ? "container" : "page"}
      testID={`pick-${props.id}`}
    >
      <SwipeRow
        id={props.id}
        surface={props.surface}
        disabled={selecting() || session.readonly() || props.fixed === true}
        leading={leading()}
        trailing={{
          label: props.actions.removeLabel,
          icon: "trash-2",
          tone: "destructive",
          onTrigger: (by) => props.actions.remove(by),
        }}
      >
        <ContextMenu
          title={props.name}
          items={menu()}
          surface={props.surface}
          disabled={selecting()}
          onOpenChange={holdMenu}
        >
          {props.children}
        </ContextMenu>
      </SwipeRow>
    </SelectableRow>
  );
}

/** 滑动的动作在读屏操作里也要有。读屏看不到露出的按钮，删除按滑到底处理：先询问。 */
export function readerActions(actions: RowActions): { label: string; onTrigger: () => void }[] {
  const { toggle } = actions;
  const remove = { label: t("delete"), onTrigger: () => actions.remove("swipe") };
  if (session.readonly()) return [];
  return toggle === null ? [remove] : [{ label: toggle.label, onTrigger: () => void toggle.run() }, remove];
}
