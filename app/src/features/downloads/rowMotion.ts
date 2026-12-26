// 增删行的过渡（DESIGN §12）：只跟随用户的操作与任务完成，数据刷新引起的变化不带动画。
import { effect, untracked } from "nsh";
import type { RowKey } from "../../shared/downloads";
import { localKey } from "../../shared/downloads";
import { downloads } from "../../store";
import { animateNextUpdate } from "../../theme";

/** 操作发出后，主机的推送通常在这段时间内到达。 */
const SETTLE_MS = 3000;
/** 一次操作的推送一起到达，看其中几行就够，不必逐个跟踪上万个任务。 */
const WATCHED = 24;

/** 用户刚操作过的行，以及操作时它是否在传输面板里。 */
const moving = new Map<RowKey, boolean>();
/** 操作的是整台主机：面板的任何增减都算。 */
let everything = false;
let expiresAt = 0;

/** 暂停、继续或删除这些行之前调用；推送可能先于应答到达。 */
export function expectMoves(keys: readonly RowKey[] | "all"): void {
  dropExpired();
  expiresAt = Date.now() + SETTLE_MS;
  if (keys === "all") {
    everything = true;
    return;
  }
  const panel = new Set(untracked(() => downloads.panel()).map(localKey));
  for (const key of keys.slice(0, WATCHED)) moving.set(key, panel.has(key));
}

function dropExpired(): void {
  if (Date.now() <= expiresAt) return;
  moving.clear();
  everything = false;
}

/** 在列表里调用一次。 */
export function useRowMotion(): void {
  let before = untracked(() => downloads.panel());
  effect(() => {
    const now = downloads.panel();
    downloads.history();
    const landed = untracked(() => hasLanded(before, now));
    const moved = untracked(() => hasMoved(before, now));
    before = now;
    if (landed || moved) animateNextUpdate();
  });
}

/** 有任务下载完，从面板落进了历史。 */
function hasLanded(before: readonly string[], now: readonly string[]): boolean {
  if (before === now) return false;
  const left = new Set(now);
  return before.some((taskId) => !left.has(taskId) && downloads.view(localKey(taskId))?.state === "completed");
}

/** 用户操作过的行消失了，或在面板与历史之间换了位置。 */
function hasMoved(before: readonly string[], now: readonly string[]): boolean {
  dropExpired();
  if (everything && before !== now) {
    everything = false;
    return true;
  }
  if (moving.size === 0) return false;
  const panel = new Set(now.map(localKey));
  let found = false;
  for (const [key, wasInPanel] of moving) {
    if (downloads.view(key) !== undefined && panel.has(key) === wasInPanel) continue;
    moving.delete(key);
    found = true;
  }
  return found;
}
