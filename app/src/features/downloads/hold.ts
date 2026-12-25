// 手指按住列表或菜单打开时不重排（DESIGN §4.1）：按下去的一定是看到的那一行，菜单也始终指向同一个任务。
import { cleanup } from "nsh";
import { downloads } from "../../store";

export type Hold = (reason: "touch" | "drag" | "menu", on: boolean) => void;

/** 滚动接管触摸时先报取消、随后才报开始拖动，中间不能放开。 */
const RELEASE_MS = 120;

export function useHold(): Hold {
  const reasons = new Set<string>();
  let timer: number | undefined;
  cleanup(() => {
    clearTimeout(timer);
    downloads.hold(false);
  });
  return (reason, on) => {
    if (on) reasons.add(reason);
    else if (!reasons.delete(reason)) return;
    clearTimeout(timer);
    if (reasons.size > 0) downloads.hold(true);
    else timer = setTimeout(() => downloads.hold(false), RELEASE_MS);
  };
}
