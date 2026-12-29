// 连接图：每个分段一格，从下往上填满，看得出哪几条还在走、哪一条落在后面。
// 与流线同一份数据：流线按文件位置画，这里每段一样大。
import type { JSX } from "nsh";
import { Canvas, computed, effect, lifecycle, reduceMotion, signal, untracked, View } from "nsh";
import type { FlowSegment } from "./flow";
import { createRelay } from "./relay";
import { cellGrid, type SegmentCell, segmentCells } from "./segmentCells";

export interface SegmentMapProps {
  /** 协议里的分段，原样传入；每次采样传新数组。 */
  segments: readonly FlowSegment[];
  /** 正在传输；停下后不标活跃，换成灰色。 */
  running: boolean;
  accessibilityLabel: string;
  testID?: string;
}

const RADIUS = 3;
/** 空格子的底、连接正在写的格子的底。 */
const EMPTY = 0.1;
const ACTIVE = 0.28;
/** 与主机的采样间隔相当。 */
const STEP_MS = 1000;

export function SegmentMap(props: SegmentMapProps): JSX.Element {
  const width = signal(0);
  const cells = computed(() => segmentCells(props.segments, props.running));
  const grid = computed(() => cellGrid(cells().length, width()));
  const relay = createRelay();
  const step = signal<{ cells: readonly SegmentCell[]; before: readonly SegmentCell[] }>({ cells: [], before: [] });
  effect(() => {
    const next = cells();
    untracked(() => {
      const { cells: shown } = step();
      // 段数变了就对不上号，直接就位。
      const moves = shown.length === next.length && !reduceMotion() && lifecycle() === "active";
      relay.next(moves ? STEP_MS : 0);
      step.set({ cells: next, before: moves ? shown : next });
    });
  });
  const height = () => grid().rows * (grid().height + grid().gap) - grid().gap;
  return (
    <View
      class="self-stretch"
      style={{ height: height() }}
      accessible
      role="image"
      accessibilityLabel={props.accessibilityLabel}
      testID={props.testID}
      onLayout={({ bounds }) => width.set(Math.round(bounds.size.width))}
    >
      <Canvas
        class={`absolute inset-0 transition-colors duration-200 ${props.running ? "text-primary" : "text-muted-foreground"}`}
        draw={(cx, size) => {
          const { columns, height: tall, gap } = grid();
          const wide = (size.width - gap * (columns - 1)) / columns;
          const { cells: now, before } = step();
          cx.fillStyle = "currentColor";
          for (const [index, cell] of now.entries()) {
            const x = (index % columns) * (wide + gap);
            const y = Math.floor(index / columns) * (tall + gap);
            cx.globalAlpha = cell.active ? ACTIVE : EMPTY;
            cx.beginPath();
            cx.roundRect(x, y, wide, tall, RADIUS);
            cx.fill();
            const from = before[index]?.share ?? cell.share;
            if (cell.share <= 0 && from <= 0) continue;
            cx.globalAlpha = 1;
            cx.beginPath();
            if (from === cell.share) cx.roundRect(x, y + tall * (1 - cell.share), wide, tall * cell.share, Math.min(RADIUS, (tall * cell.share) / 2));
            else cx.roundRect(x, relay.between(y + tall * (1 - from), y + tall * (1 - cell.share)), wide, relay.between(tall * from, tall * cell.share), RADIUS);
            cx.fill();
          }
        }}
      />
    </View>
  );
}
