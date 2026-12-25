// 动画值的两种走法与增删行的过渡，都尊重「减少动态效果」。
import { type AnimatedValue, LayoutAnimation, reduceMotion, untracked } from "nsh";
import { duration, easeOut, spring } from "./tokens";

/** 按时长走到目标；减少动态效果时直接到位。结束（含被打断）后 resolve。 */
export async function ease(value: AnimatedValue, to: number, ms: number = duration.base): Promise<boolean> {
  if (untracked(reduceMotion)) {
    value.set(to);
    return true;
  }
  return (await value.timing(to, { duration: ms, easing: easeOut })).finished;
}

/**
 * 让紧接着的一次更新带过渡：新行淡入，移走的行淡出，其余行滑到新位置；减少动态效果时只淡入淡出。
 * 只在用户操作与任务完成引起的增删之前调用，数据刷新不要调用。
 */
export function animateNextUpdate(): void {
  const fade = { type: "easeOut", property: "opacity" } as const;
  LayoutAnimation.configureNext({
    duration: duration.base,
    create: fade,
    delete: fade,
    ...(untracked(reduceMotion) ? {} : { update: { type: "easeOut" } }),
  });
}

/** 跟手元素松手后的归位：接住手指速度（点 / 秒）。 */
export async function settle(value: AnimatedValue, to: number, velocity = 0): Promise<boolean> {
  if (untracked(reduceMotion)) {
    value.set(to);
    return true;
  }
  return (await value.spring(to, { ...spring, velocity })).finished;
}
