// 普通进度线：更新、导出、容量等非传输场景，以及底部栏上沿的总进度。
import type { JSX } from "nsh";
import { Canvas, createAnimatedValue, effect, lifecycle, reduceMotion, View } from "nsh";

export interface ProgressLineProps {
  /** 0-1;null = 总量未知。 */
  value: number | null;
  /** 读屏名称；百分比自动读出。 */
  accessibilityLabel: string;
  /** 默认 `primary`。 */
  tone?: "primary" | "warning" | "error";
  /** 高度（点），默认 4。 */
  height?: 2 | 4;
}

const COLORS = { primary: "text-primary", warning: "text-warning", error: "text-destructive" };

export function ProgressLine(props: ProgressLineProps): JSX.Element {
  const value = () => Math.min(1, Math.max(0, props.value ?? 0));
  return (
    <View
      class={`self-stretch overflow-hidden rounded-full bg-muted ${COLORS[props.tone ?? "primary"]}`}
      style={{ height: props.height ?? 4 }}
      accessible
      role="progressbar"
      accessibilityLabel={props.accessibilityLabel}
      accessibilityValue={props.value === null ? undefined : { min: 0, max: 100, now: Math.round(value() * 100) }}
      accessibilityState={{ busy: props.value === null }}
    >
      <If when={props.value === null} else={<Fill value={value()} />}>
        <LoadingBand moving />
      </If>
    </View>
  );
}

function Fill(props: { value: number }): JSX.Element {
  return (
    <View
      class="absolute inset-0 origin-left bg-current transition-transform duration-200 ease-out motion-reduce:transition-none"
      style={{ scale: [props.value, 1] }}
    />
  );
}

/** 总量未知：一段光带来回走；停下或减少动态效果时是静止的淡色。颜色取外层文字色。 */
export function LoadingBand(props: { moving: boolean }): JSX.Element {
  const travel = createAnimatedValue(0);
  const moving = () => props.moving && !reduceMotion() && lifecycle() === "active";
  effect(() => {
    if (!moving()) return;
    void travel.keyframes([0, 1], { duration: 1400, iterations: "infinite", easing: "easeInOut" });
    return () => void travel.stop();
  });
  return (
    <Canvas
      class="absolute inset-0"
      draw={(cx, size) => {
        cx.fillStyle = "currentColor";
        if (!moving()) {
          cx.globalAlpha = 0.28;
          cx.fillRect(0, 0, size.width, size.height);
          return;
        }
        const band = size.width * 0.3;
        cx.fillRect(travel.interpolate({ inputRange: [0, 1], outputRange: [-band, size.width] }), 0, band, size.height);
      }}
    />
  );
}
