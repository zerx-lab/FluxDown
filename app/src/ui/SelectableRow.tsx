// 多选中的列表行：整行点按勾选，沿左侧勾选区上下划过可连续选择。不在多选时原样显示内容。
import type { GestureResponderEvent, JSX, ViewRef } from "nsh";
import { cleanup, View } from "nsh";
import { Checkbox as BaseCheckbox } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { Icon } from "./Icon";
import type { RowMargin } from "./pageHost";

export interface SelectableRowProps {
  /** 是否正在多选。 */
  selecting: boolean;
  selected: boolean;
  onSelect: (selected: boolean) => void;
  /** 读屏名称：这一行是什么。 */
  accessibilityLabel: string;
  /** 与里面的 `Row` 相同，默认 `container`。 */
  margin?: RowMargin;
  testID?: string;
  /** 行内容；多选时里面的按钮不响应。 */
  children: JSX.Element;
}

/** 勾选区宽度；内容向右让出同样的距离。 */
const GUTTER = 48;

interface Entry {
  node: () => ViewRef | undefined;
  selecting: () => boolean;
  selected: () => boolean;
  select: (selected: boolean) => void;
}

/** 屏幕上的行；划选时按位置找到经过的行。 */
const mounted = new Set<Entry>();

interface Sweep {
  /** 划过的行统一变成这个状态：与起点那一行相反。 */
  target: boolean;
  /** 已处理到的位置。 */
  y: number;
  rows: { entry: Entry; top: number; bottom: number }[];
}

let sweep: Sweep | undefined;

async function beginSweep(from: Entry, y: number): Promise<void> {
  const current: Sweep = { target: !from.selected(), y, rows: [] };
  sweep = current;
  apply(from, current.target);
  const rows = await Promise.all(
    [...mounted].map(async (entry) => {
      const box = entry.selecting() ? await entry.node()?.measure() : null;
      return box ? [{ entry, top: box.pagePosition.y, bottom: box.pagePosition.y + box.bounds.size.height }] : [];
    }),
  );
  current.rows = rows.flat();
}

function apply(entry: Entry, target: boolean): void {
  if (entry.selected() === target) return;
  entry.select(target);
  Haptics.selection();
}

/** 手指快时两次事件会跨过几行，按经过的整段处理。 */
function sweepTo(y: number): void {
  // 行的位置还没量好时先不推进，量好后从起点补上。
  if (!sweep || sweep.rows.length === 0) return;
  const top = Math.min(sweep.y, y);
  const bottom = Math.max(sweep.y, y);
  sweep.y = y;
  for (const row of sweep.rows) {
    if (row.bottom > top && row.top <= bottom) apply(row.entry, sweep.target);
  }
}

export function SelectableRow(props: SelectableRowProps): JSX.Element {
  let node: ViewRef | undefined;
  const entry: Entry = {
    node: () => node,
    selecting: () => props.selecting,
    selected: () => props.selected,
    select: (selected) => props.onSelect(selected),
  };
  mounted.add(entry);
  cleanup(() => mounted.delete(entry));

  const toggle = (selected: boolean) => {
    Haptics.selection();
    props.onSelect(selected);
  };
  const finish = (event: GestureResponderEvent) => {
    sweepTo(event.pageY);
    sweep = undefined;
  };

  return (
    <View
      ref={(ref: ViewRef) => {
        node = ref;
      }}
      class={`transition-colors duration-120 ease-out ${props.selecting && props.selected ? "bg-primary-soft" : ""}`}
    >
      <View style={{ paddingLeft: props.selecting ? GUTTER : 0 }} accessibilityElementsHidden={props.selecting}>
        {props.children}
      </View>
      <If when={props.selecting}>
        <BaseCheckbox
          checked={props.selected}
          onChange={({ checked }) => toggle(checked)}
          accessibilityLabel={props.accessibilityLabel}
          testID={props.testID}
          class={`absolute inset-0 flex-row items-center pl-4 active:bg-foreground/5 ${props.margin === "page" ? "@[600px]:pl-6" : ""}`}
          indicatorClass="group size-6 shrink-0 items-center justify-center rounded-full border-2 border-muted-foreground transition-colors duration-120 ease-out checked:border-primary checked:bg-primary"
          indicator={
            <View class="hidden text-primary-foreground group-checked:flex">
              <Icon name="check" size={16} />
            </View>
          }
        />
        {/* 划选区盖在勾选框上方：可按控件里面的手势收不到，所以并列放置，点按同样切换。 */}
        <View
          class="absolute bottom-0 left-0 top-0"
          style={{ width: GUTTER + 8 }}
          accessibilityElementsHidden
          testID={props.testID && `${props.testID}-sweep`}
          onPress={() => toggle(!props.selected)}
          panActivation={{ activeOffsetY: 6, failOffsetX: 12 }}
          onResponderGrant={(event) => void beginSweep(entry, event.pageY)}
          onResponderMove={(event) => sweepTo(event.pageY)}
          onResponderRelease={finish}
          onResponderTerminate={finish}
        />
      </If>
    </View>
  );
}
