// 滑动行的判定（纯函数）：手指在哪里算越过触发点，松手后停在哪里。

export type SwipeSide = "leading" | "trailing";

/** 右滑触发点，也是左滑露出按钮的宽度。 */
export const REVEAL = 88;

/** 行移动了 `offset`（右为正）时，现在松手会执行哪一侧；拖回来就重新变成 null。 */
export function armedSide(offset: number, width: number, has: Record<SwipeSide, boolean>): SwipeSide | null {
  if (has.leading && offset >= REVEAL) return "leading";
  if (has.trailing && offset <= -Math.max(REVEAL + 56, width * 0.55)) return "trailing";
  return null;
}

/** 没有执行动作时，松手后是否停在露出按钮的位置：按速度顺势判断。 */
export function staysOpen(offset: number, velocity: number): boolean {
  return offset + velocity * 0.15 < -REVEAL / 2;
}
