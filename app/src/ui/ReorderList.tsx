// 可拖动排序的列表，供队列与规则。按住把手直接拖动，其余行让位；点按把手给出「上移 / 下移」。
// 放在 `Section` 或 `Card` 里；项数以一两屏为宜，不做虚拟化。
import type { GestureResponderEvent, JSX, PanEvent } from "nsh";
import { batch, createAnimatedValue, platform, signal, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { settle } from "../theme/motion";
import { IconButton } from "./Button";
import { SystemReorderHandle } from "./ios/menusHandle";
import { ActionMenu } from "./menus";
import { moved, shiftOf, slotAt, slotOffset } from "./reorder";
import { uiStrings } from "./strings";
import type { ActionItem } from "./types";

export interface ReorderListProps<T> {
  items: readonly T[];
  keyOf: (item: T) => string;
  /** 每一项的名称，给读屏用。 */
  labelOf: (item: T) => string;
  /** 给出新顺序，由外层写回 `items`；不写回就回到原位。 */
  onReorder: (items: T[], move: { from: number; to: number }) => void;
  /** 只读时不显示把手。 */
  disabled?: boolean;
  /** 行内容，通常是 `Row`；把手自动加在右侧。 */
  children: (item: () => T, index: () => number) => JSX.Element;
}

interface Drag {
  key: string;
  from: number;
  to: number;
  heights: readonly number[];
}

export interface ReorderHandleProps {
  /** 读屏名称。 */
  label: string;
  /** 这一项的名称。 */
  name: string;
  /** 做得到的移动：第一项没有上移，最后一项没有下移。 */
  items: readonly ActionItem[];
}

const Handle = platform.os === "ios" ? SystemReorderHandle : MenuHandle;

function MenuHandle(props: ReorderHandleProps): JSX.Element {
  return <ActionMenu trigger={<IconButton icon="grip-vertical" tone="muted" label={props.label} />} items={props.items} />;
}

export function ReorderList<T>(props: ReorderListProps<T>): JSX.Element {
  const y = createAnimatedValue(0);
  const drag = signal<Drag | null>(null);
  /** 松手后正在归位；此时不接受新的拖动。 */
  const settling = signal(false);
  const heights = new Map<string, number>();
  let grabbedAt = 0;

  const begin = (index: number, event: GestureResponderEvent) => {
    if (drag()) return;
    grabbedAt = event.pageY;
    drag.set({
      key: props.keyOf(props.items[index]),
      from: index,
      to: index,
      heights: props.items.map((item) => heights.get(props.keyOf(item)) ?? 0),
    });
    Haptics.impact("light");
  };
  const follow = (event: GestureResponderEvent) => {
    const current = drag();
    if (!current || settling()) return;
    const to = slotAt(current.heights, current.from, event.pageY - grabbedAt);
    if (to === current.to) return;
    drag.set({ ...current, to });
    Haptics.selection();
  };
  const drop = async ({ cancelled, velocity }: PanEvent) => {
    const current = drag();
    if (!current || settling()) return;
    const target = { ...current, to: cancelled ? current.from : current.to };
    batch(() => {
      settling.set(true);
      drag.set(target);
    });
    await settle(y, slotOffset(target.heights, target.from, target.to), velocity.y);
    batch(() => {
      settling.set(false);
      drag.set(null);
      // 拖动期间列表被外部改过时不套用。
      const same = props.items.length === target.heights.length && props.keyOf(props.items[target.from]) === target.key;
      if (same && target.to !== target.from) move(target.from, target.to);
    });
    y.set(0);
  };

  const move = (from: number, to: number) => props.onReorder(moved(props.items, from, to), { from, to });
  const menu = (index: number): ActionItem[] => {
    const items: ActionItem[] = [];
    if (index > 0) items.push({ id: "up", label: uiStrings().moveUp, icon: "arrow-up", onSelect: () => move(index, index - 1) });
    if (index < props.items.length - 1)
      items.push({ id: "down", label: uiStrings().moveDown, icon: "arrow-down", onSelect: () => move(index, index + 1) });
    return items;
  };

  return (
    <View class="self-stretch">
      <Each of={props.items} key={(item) => props.keyOf(item)}>
        {(item, index) => {
          const dragged = () => drag()?.key === props.keyOf(item());
          const shift = () => {
            const current = drag();
            return current ? shiftOf(index(), current.from, current.to, current.heights[current.from]) : 0;
          };
          return (
            <View
              // 松手写回顺序的同一次更新里去掉过渡，让位的行直接落在新位置，不会再弹一下。
              class={`flex-row items-center ${dragged() ? "z-10 rounded-control bg-raised shadow-float" : drag() ? "transition-transform duration-200 ease-out motion-reduce:transition-none" : ""}`}
              style={{ translate: [0, dragged() ? y : shift()] }}
              onLayout={({ bounds }) => heights.set(props.keyOf(item()), bounds.size.height)}
            >
              <View class="min-w-0 flex-1">{props.children(item, index)}</View>
              <If when={!props.disabled && props.items.length > 1}>
                <View
                  class="shrink-0 pr-1"
                  pan={drag() === null || (dragged() && !settling()) ? { y } : undefined}
                  panActivation={{ activeOffsetY: 4 }}
                  onResponderGrant={(event) => begin(index(), event)}
                  onResponderMove={follow}
                  onPanEnd={(event) => void drop(event)}
                >
                  <Handle
                    label={`${uiStrings().reorder} ${props.labelOf(item())}`}
                    name={props.labelOf(item())}
                    items={menu(index())}
                  />
                </View>
              </If>
            </View>
          );
        }}
      </Each>
    </View>
  );
}
