// 把长任务切成小段：写成生成器，每做一小步 `yield` 一次，由执行方决定何时停下、之后接着做。

export type Steps<T = void> = Generator<undefined, T>;

/** 一帧约 16 ms，留一半给绘制和触摸。 */
const SLICE_MS = 8;
/** 归并前每段的长度，也是归并时每步的行数。 */
const RUN = 256;

/** 从现在起做满一段后返回真。 */
export function sliceTimer(): () => boolean {
  const end = performance.now() + SLICE_MS;
  return () => performance.now() >= end;
}

/** 接着做；做完返回真，`pause()` 为真时停下并返回假。 */
export function runSteps(steps: Steps, pause: () => boolean): boolean {
  while (steps.next().done !== true) if (pause()) return false;
  return true;
}

/** 不停顿地做完。 */
export function finish<T>(steps: Steps<T>): T {
  for (;;) {
    const step = steps.next();
    if (step.done === true) return step.value;
  }
}

/** 稳定排序，返回新数组。 */
export function* sortInSteps<T>(items: readonly T[], compare: (left: T, right: T) => number): Steps<T[]> {
  let runs: T[][] = [];
  for (let at = 0; at < items.length; at += RUN) {
    runs.push(items.slice(at, at + RUN).sort(compare));
    yield;
  }
  while (runs.length > 1) {
    const merged: T[][] = [];
    for (let at = 0; at < runs.length; at += 2) {
      const [left, right] = [runs[at], runs[at + 1]];
      merged.push(right === undefined ? left : yield* merge(left, right, compare));
    }
    runs = merged;
  }
  return runs[0] ?? [];
}

function* merge<T>(left: readonly T[], right: readonly T[], compare: (left: T, right: T) => number): Steps<T[]> {
  const merged: T[] = [];
  let at = 0;
  let other = 0;
  // 已经前后相接的两段不必逐个比较。
  const joined = compare(left[left.length - 1], right[0]) <= 0;
  while (at < left.length || other < right.length) {
    const takeLeft =
      other >= right.length || (at < left.length && (joined || compare(left[at], right[other]) <= 0));
    merged.push(takeLeft ? left[at++] : right[other++]);
    if (merged.length % RUN === 0) yield;
  }
  return merged;
}
