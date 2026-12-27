// 新任务进入传输面板：淡入并从下方上移 8 点，底色高亮一次。
import type { JSX } from "nsh";
import { createAnimatedValue, createMotion, reduceMotion, untracked, View } from "nsh";
import { duration } from "../theme/tokens";

export interface ArrivalProps {
  /** 刚由用户新建。只看第一次渲染时的值，之后不再重播。 */
  fresh: boolean;
  children: JSX.Element;
}

/** 高亮先停留再退去，给人时间找到新行。 */
const GLOW = { frames: [1, 1, 0], ms: 1600 };

export function Arrival(props: ArrivalProps): JSX.Element {
  if (!untracked(() => props.fresh)) return <View class="self-stretch">{props.children}</View>;
  const still = untracked(reduceMotion);
  const motion = createMotion({
    enter: {
      keyframes: still ? { opacity: [0, 1] } : { opacity: [0, 1], translateY: [8, 0] },
      ignoreReduceMotion: true,
    },
    duration: duration.slow,
    easing: "easeOut",
  });
  const glow = createAnimatedValue(1);
  void glow.keyframes(GLOW.frames, { duration: GLOW.ms, easing: "easeOut" });
  return (
    <View class="self-stretch" style={motion.style}>
      <View class="absolute inset-0 bg-primary-soft" style={{ opacity: glow, pointerEvents: "none" }} />
      {props.children}
    </View>
  );
}
