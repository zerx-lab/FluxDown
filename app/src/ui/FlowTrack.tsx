// 流线：按真实分段画的进度，每个连接各自推进。只在传输场景使用；普通进度用 `ProgressLine`。
// 整条画在一块画布上，更新时只重画，不增减节点。
import type { AnimatedNode, JSX } from "nsh";
import { Canvas, type CanvasRenderingContext2D, colorScheme, computed, signal, View } from "nsh";
import { createFlowMotion, FLOW_COLORS, type FlowTrackProps, flowValue, frameOf } from "./flowMotion";
import { LoadingBand } from "./progress";

export type { FlowSegment } from "./flow";
export type { FlowState, FlowTrackProps } from "./flowMotion";

/**
 * `min`：一小段最窄的宽度，更窄就合并；宽于 `from` 的才在两段之间留 `gap` 宽的缝。
 * `pending`：连接尚未写到的区间有多淡；面积大的要更淡，一眼看到的才是下好的部分。
 * `radius`：留了缝的小段的圆角。`tube`：画成玻璃管，轨道下凹、已完成的部分有高光。`tip`：写入处的亮头有多长。
 */
const LOOKS = {
  line: { height: "h-1", min: 3, from: 5, gap: 1, pending: 0.28, radius: 0, tube: false, tip: 0 },
  slim: { height: "h-1.5", min: 4, from: 6, gap: 1.5, pending: 0.2, radius: 1.5, tube: true, tip: 0 },
  bar: { height: "h-3.5", min: 5, from: 8, gap: 2, pending: 0.16, radius: 3, tube: true, tip: 20 },
} as const;

/** 轨道的凹陷：上缘落下一道浅影，下缘接住一点光。 */
const GROOVE = "linear-gradient(to bottom, rgb(0 0 0 / 0.1), rgb(0 0 0 / 0) 45%, rgb(255 255 255 / 0) 75%, rgb(255 255 255 / 0.14))";

/** 盖在已完成部分上的光：上半是高光，下缘收暗。颜色仍由状态决定。 */
function tubeLight(cx: CanvasRenderingContext2D, height: number) {
  const light = cx.createLinearGradient(0, 0, 0, height);
  light.addColorStop(0, "rgb(255 255 255 / 0.42)");
  light.addColorStop(0.42, "rgb(255 255 255 / 0.1)");
  light.addColorStop(0.55, "rgb(255 255 255 / 0)");
  light.addColorStop(0.55, "rgb(0 0 0 / 0)");
  light.addColorStop(1, "rgb(0 0 0 / 0.12)");
  return light;
}

/** 写入处的亮头，画在以右缘为原点的坐标里。浅色的轨道本来就亮，亮头太强会把边缘冲淡。 */
function tipLight(cx: CanvasRenderingContext2D, length: number) {
  const light = cx.createLinearGradient(-length, 0, 0, 0);
  light.addColorStop(0, "rgb(255 255 255 / 0)");
  light.addColorStop(1, colorScheme() === "dark" ? "rgb(255 255 255 / 0.55)" : "rgb(255 255 255 / 0.18)");
  return light;
}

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
        <If when={look().tube}>
          <View class="absolute inset-0" style={{ backgroundImage: GROOVE, pointerEvents: "none" }} />
        </If>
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
        const { from, gap, pending, radius, tube, tip } = look();
        const { height } = size;
        const light = tube ? tubeLight(cx, height) : null;
        const glow = tip > 0 && props.track.state === "running" ? tipLight(cx, tip) : null;
        for (const move of motion.moves()) {
          const { part } = move;
          const left = part.start * size.width;
          const span = (part.end - part.start) * size.width;
          const apart = span >= from;
          const inner = apart && part.end < 1 ? span - gap : span;
          // 没有分段信息的一整条，右端是半圆；挤在一起的小格不带圆角，不然像锯齿。
          const corner = !tube ? 0 : motion.whole() ? height / 2 : apart ? radius : 0;
          const shape = (width: number | AnimatedNode) => {
            cx.beginPath();
            if (corner > 0) cx.roundRect(left, 0, width, height, corner);
            else cx.rect(left, 0, width, height);
          };
          cx.fillStyle = "currentColor";
          if (part.active) {
            cx.globalAlpha = pending;
            shape(inner);
            cx.fill();
            cx.globalAlpha = 1;
          }
          if (part.head <= part.start) continue;
          shape(motion.headAt(move, (at) => Math.min(inner, at * size.width - left)));
          cx.fill();
          if (light === null) continue;
          cx.fillStyle = light;
          cx.fill();
          if (glow === null || !(part.active || motion.whole()) || span < tip) continue;
          cx.save();
          cx.clip();
          cx.translate(motion.headAt(move, (at) => Math.min(left + inner, at * size.width)), 0);
          cx.fillStyle = glow;
          cx.fillRect(-tip, 0, tip, height);
          cx.restore();
        }
      }}
    />
  );
}
