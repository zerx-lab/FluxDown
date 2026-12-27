// 采样驱动的动画：每来一个采样，从上一段的终点接着走一段。
// 同一个动画值在 0 与 1 之间来回：换方向时旧画面停在自己的终点，新画面从起点出发，
// 两者谁先生效都不会闪，也不必为每个采样新建动画值。
import { type AnimatedNode, createAnimatedValue } from "nsh";

export interface Relay {
  /** 开始新的一段；`ms` 为 0 时直接停在终点。 */
  next: (ms: number) => void;
  /** 本段里从 `from` 匀速走到 `to`；在 `next` 之后重画时取用。 */
  between: (from: number, to: number) => AnimatedNode;
}

/** 进度与曲线每秒只走几个点，30 帧足够，长时间下载更省电。 */
const FRAME_RATE = 30;

export function createRelay(): Relay {
  const phase = createAnimatedValue(1);
  let target = 1;
  return {
    next: (ms) => {
      phase.set(target);
      if (ms <= 0) return;
      target = 1 - target;
      void phase.timing(target, { duration: ms, easing: "linear", frameRate: FRAME_RATE });
    },
    between: (from, to) => phase.interpolate({ inputRange: [0, 1], outputRange: target === 1 ? [from, to] : [to, from] }),
  };
}
