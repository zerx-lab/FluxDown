// 流线：按真实分段画的进度，每个连接各自推进。只在传输场景使用；普通进度用 `ProgressLine`。
// 整条画在一块画布上，更新时只重画，不增减节点。
import type { AnimatedNode, JSX } from "nsh";
import { Canvas, computed, signal, View } from "nsh";
import { createFlowMotion, FLOW_COLORS, type FlowTrackProps, flowValue, frameOf } from "./flowMotion";
import { adaptiveGlass } from "./glass";
import { LoadingBand } from "./progress";

export type { FlowSegment } from "./flow";
export type { FlowState, FlowTrackProps } from "./flowMotion";

/**
 * `min`：一小段最窄的宽度，更窄就合并；宽于 `from` 的才在两段之间留 `gap` 宽的缝。
 * `pending`：连接尚未写到的区间有多淡；面积大的要更淡，一眼看到的才是下好的部分。
 * `radius`：留了缝的小段的圆角。`tube`：轨道是一根玻璃管，纯色的进度在里面，四周露出 3 宽的管壁。
 */
const LOOKS = {
  line: { height: "h-1", min: 3, from: 5, gap: 1, pending: 0.28, radius: 0, tube: false },
  slim: { height: "h-1.5", min: 4, from: 6, gap: 1.5, pending: 0.2, radius: 1.5, tube: false },
  bar: { height: "h-4", min: 5, from: 8, gap: 2, pending: 0.16, radius: 2.5, tube: true },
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
      <View class={`self-stretch rounded-full bg-muted transition-colors duration-200 ${look().height} ${FLOW_COLORS[props.state]}`}>
        {/* 玻璃垫在进度下面：盖在上面会折射、冲淡颜色，看不准每段走到哪。没有这种材质的系统只剩底色。 */}
        <If when={look().tube}>
          <View class="absolute inset-0 rounded-full" style={{ glassEffect: adaptiveGlass(), pointerEvents: "none" }} />
        </If>
        <View class={`absolute overflow-hidden rounded-full ${look().tube ? "inset-[3px]" : "inset-0"}`}>
          <If when={known()} else={<LoadingBand moving={props.state === "running"} />}>
            <FlowParts track={props} />
          </If>
        </View>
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
        const { from, gap, pending, radius } = look();
        const { height } = size;
        cx.fillStyle = "currentColor";
        for (const move of motion.moves()) {
          const { part } = move;
          const left = part.start * size.width;
          const span = (part.end - part.start) * size.width;
          const apart = span >= from;
          const inner = apart && part.end < 1 ? span - gap : span;
          // 没有分段信息的一整条，右端是半圆；挤在一起的小格不带圆角，不然像锯齿。
          const corner = radius === 0 ? 0 : motion.whole() ? height / 2 : apart ? radius : 0;
          const shape = (width: number | AnimatedNode) => {
            cx.beginPath();
            if (corner > 0) cx.roundRect(left, 0, width, height, corner);
            else cx.rect(left, 0, width, height);
          };
          if (part.active) {
            cx.globalAlpha = pending;
            shape(inner);
            cx.fill();
            cx.globalAlpha = 1;
          }
          if (part.head <= part.start) continue;
          shape(motion.headAt(move, (at) => Math.min(inner, at * size.width - left)));
          cx.fill();
        }
      }}
    />
  );
}
