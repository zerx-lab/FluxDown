// 流线：按真实分段画的进度，每个连接各自推进。只在传输场景使用；普通进度用 `ProgressLine`。
// 整条画在一块画布上，更新时只重画，不增减节点。
import type { JSX } from "nsh";
import { Canvas, computed, signal, View } from "nsh";
import { createFlowMotion, FLOW_COLORS, type FlowTrackProps, flowValue, frameOf } from "./flowMotion";
import { LoadingBand } from "./progress";

export type { FlowSegment } from "./flow";
export type { FlowState, FlowTrackProps } from "./flowMotion";

/**
 * `min`：一小段最窄的宽度，更窄就合并；宽于 `from` 的才在两段之间留 `gap` 宽的缝。
 * `pending`：连接尚未写到的区间有多淡；面积大的要更淡，一眼看到的才是下好的部分。
 */
const LOOKS = {
  line: { height: "h-1", min: 3, from: 5, gap: 1, pending: 0.28 },
  bar: { height: "h-3", min: 5, from: 8, gap: 2, pending: 0.16 },
} as const;

export function FlowTrack(props: FlowTrackProps): JSX.Element {
  const known = () => flowValue(props) !== undefined;
  const look = () => LOOKS[props.variant ?? "line"];
  return (
    <View
      class="self-stretch"
      accessible
      role="progressbar"
      accessibilityLabel={props.accessibilityLabel}
      accessibilityValue={flowValue(props)}
      accessibilityState={{ busy: !known() && props.state === "running" }}
      testID={props.testID}
    >
      <View class={`self-stretch overflow-hidden rounded-full bg-muted transition-colors duration-200 ${look().height} ${FLOW_COLORS[props.state]}`}>
        <If when={known()} else={<LoadingBand moving={props.state === "running"} />}>
          <FlowParts track={props} />
        </If>
      </View>
    </View>
  );
}

function FlowParts(props: { track: FlowTrackProps }): JSX.Element {
  const width = signal(0);
  const look = () => LOOKS[props.track.variant ?? "line"];
  const frame = computed(() => frameOf(props.track, width() / look().min));
  const motion = createFlowMotion(props.track, frame);
  return (
    <Canvas
      class="absolute inset-0"
      onLayout={({ bounds }) => width.set(Math.round(bounds.size.width))}
      draw={(cx, size) => {
        const { from, gap, pending } = look();
        cx.fillStyle = "currentColor";
        for (const move of motion.moves()) {
          const { part } = move;
          const left = part.start * size.width;
          const span = (part.end - part.start) * size.width;
          const inner = span >= from && part.end < 1 ? span - gap : span;
          if (part.active) {
            cx.globalAlpha = pending;
            cx.fillRect(left, 0, inner, size.height);
            cx.globalAlpha = 1;
          }
          if (part.head <= part.start) continue;
          cx.fillRect(left, 0, motion.headAt(move, (at) => Math.min(inner, at * size.width - left)), size.height);
        }
      }}
    />
  );
}
