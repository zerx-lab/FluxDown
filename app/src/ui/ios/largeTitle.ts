// iOS 根页的大标题：什么时候收进了标题栏，以及程序滚回顶部时怎样让它重新展开。
import type { ListRef, ScrollRef } from "nsh";
import { batch, cleanup, computed, safeArea, signal, untracked } from "nsh";
import { isShort } from "../env";

/** 大标题那一行的高度。 */
const TITLE_ROW = 52;

/** 标题栏（不含状态栏）高过它，就是大标题展开着。单行标题栏竖屏 54、横屏 78，展开时 100 以上。 */
const EXPANDED = 90;

/** 比任何顶部都远；系统停在最顶端。 */
export const FAR_ABOVE = 100_000;

/** 系统滚动动画的时长，放完再展开标题。 */
const GLIDE_MS = 400;

export interface LargeTitle {
  /** `headerLargeTitle` 的值。 */
  readonly on: () => boolean;
  /** 加在滚动内容上方的空白。 */
  readonly room: () => number;
  /** 标题栏里是单行标题，内容已经滚上去。 */
  readonly collapsed: () => boolean;
  /** 页面内容量到的标题栏下沿。 */
  readonly measure: (top: number) => void;
  readonly onRest: (offset: number) => void;
  readonly scrollToTop: (view: ScrollRef | ListRef, animated: boolean) => void;
  /** 手指接管滚动，不再继续。 */
  readonly cancel: () => void;
}

/** 在组件体内调用。 */
export function createLargeTitle(): LargeTitle {
  const on = signal(true);
  const room = signal(0);
  const top = signal(0);
  const scrolled = signal(false);
  // 横屏没有大标题，标题栏高度不变，只能看停在哪里。
  const collapsed = computed(() => top() > 0 && top() - safeArea().top < EXPANDED && (!isShort() || scrolled()));
  let timer: number | undefined;
  const settle = () => {
    clearTimeout(timer);
    timer = undefined;
    batch(() => {
      on.set(true);
      room.set(0);
    });
  };
  cleanup(() => clearTimeout(timer));
  return {
    on: () => on(),
    room: () => room(),
    collapsed: () => collapsed(),
    measure: (value) => top.set(value),
    onRest: (offset) => scrolled.set(offset > TITLE_ROW - untracked(top)),
    cancel: settle,
    // 系统只在手指滚动时展开大标题。程序要先多留一行空白，滚到大标题的下沿，
    // 再把标题重新挂一次：内容停在顶端，系统就按展开的样子画，内容的位置不变。
    scrollToTop: (view, animated) => {
      settle();
      scrolled.set(false);
      if (!untracked(collapsed)) {
        view.scrollTo({ y: -FAR_ABOVE, animated });
        return;
      }
      room.set(TITLE_ROW);
      timer = setTimeout(() => {
        view.scrollTo({ y: -FAR_ABOVE, animated });
        timer = setTimeout(
          () => {
            batch(() => {
              on.set(false);
              room.set(untracked(top) + TITLE_ROW);
            });
            timer = setTimeout(settle);
          },
          animated ? GLIDE_MS : 0,
        );
      });
    },
  };
}
