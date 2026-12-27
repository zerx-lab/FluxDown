// 页面的滚动：标题栏怎么接上自带滚动的列表，停在哪里，视图重建（转屏、折叠屏开合）后怎么回去。
import type { AnimatedValue, Edges, JSX, ListRef, ReadonlyListSource, ScrollRef, Signal } from "nsh";
import { context, createAnimatedValue, effect, reduceMotion, signal, untracked } from "nsh";
import { closeSwipeRows } from "./SwipeRow";

/** 视口起点处的那一行。换了排法行高会变，按点数恢复会落到别的行。 */
interface RowAnchor {
  readonly key: string;
  readonly index: number;
  /** 这一行有多少已经滚过视口起点。 */
  readonly offset: number;
}

/** 页面停在哪里。由外层保管，比页面视图活得久。 */
export interface ScrollMemory {
  /** 停下的位置（点）。 */
  offset: number;
  /** 停在列表头里、或页面没有列表时为 null，按 `offset` 恢复。 */
  row: RowAnchor | null;
}

export const createScrollMemory = (): ScrollMemory => ({ offset: 0, row: null });

/** 忘掉位置，下次从头开始。 */
export function resetScroll(memory: ScrollMemory): void {
  memory.offset = 0;
  memory.row = null;
}

/** 一页的滚动容器，整页滚动与自带滚动的列表共用。 */
export interface Scroller {
  readonly memory: ScrollMemory;
  /** 装好时滚到哪里（`contentOffset`）。原来就在顶部时没有：给 0 会停在标题栏底下，不给才由滚动视图自己让开。 */
  readonly start: { y: number } | undefined;
  /** 滚动量，自绘的标题栏据此淡入。 */
  readonly value: AnimatedValue;
  /** 装好之前为 null。 */
  readonly view: () => ScrollRef | ListRef | null;
  readonly attach: (view: ScrollRef | ListRef) => void;
  readonly onDragStart: () => void;
  /** 滚动停下。恢复位置引起的不算，返回 false。 */
  readonly onRest: (offset: number) => boolean;
  readonly toTop: (animated?: boolean) => void;
}

/** 标题栏由系统绘制时，还要让它知道滚动的进展。 */
interface ScrollHooks {
  /** 默认滚到 0。 */
  scrollToTop?: (view: ScrollRef | ListRef, animated: boolean) => void;
  onDragStart?: () => void;
  onRest?: (offset: number) => void;
}

/** 没有外层保管时（单独使用 `Page`）只管这一次。 */
export function createScroller(memory: ScrollMemory = createScrollMemory(), hooks: ScrollHooks = {}): Scroller {
  const { scrollToTop = (node, animated) => node.scrollTo({ y: 0, animated }) } = hooks;
  const value = createAnimatedValue(memory.offset);
  const view = signal<ScrollRef | ListRef | null>(null);
  // Android 恢复位置之后也报一次停下。窗口变高时可能到不了原处，记下它，转回去就回不到原来的行。
  let restoring = memory.offset > 0;
  return {
    memory,
    get start() {
      return memory.offset > 0 ? { y: memory.offset } : undefined;
    },
    value,
    view: () => view(),
    attach: (node) => view.set(node),
    onDragStart: () => {
      restoring = false;
      hooks.onDragStart?.();
      closeSwipeRows();
    },
    onRest: (offset) => {
      hooks.onRest?.(offset);
      if (restoring) {
        restoring = false;
        return false;
      }
      memory.offset = offset;
      memory.row = null;
      return true;
    },
    toTop: (animated = true) => {
      // iOS 不报告程序滚动的停下，在这里就忘掉原来的位置。
      restoring = false;
      resetScroll(memory);
      const node = untracked(view);
      if (node !== null) scrollToTop(node, animated && !untracked(reduceMotion));
    },
  };
}

/** 外层要求时滚回顶部；内容换成另一份时直接回到顶部。 */
export function followTop(scroller: Scroller, requests: () => number, contentKey: () => string | undefined): void {
  const onChange = (read: () => unknown, run: () => void) => {
    let seen = untracked(read);
    effect(() => {
      const now = read();
      if (now === seen) return;
      seen = now;
      run();
    });
  };
  onChange(requests, () => scroller.toTop());
  onChange(contentKey, () => scroller.toTop(false));
}

interface ScrollReport {
  offset: { y: number };
}

/** 内容滚上去这么多，头部卡片里的名称就被标题栏盖住了。 */
const NAME_COVERED = 72;

/** 只为换标题，不必每帧都报。 */
export const SCROLL_REPORT_MS = 100;

/** 二级页换紧凑标题用的滚动处理函数。`topInset` 是停在顶部时内容让开的高度。 */
export const coveredBy =
  (topInset: () => number, covered: Signal<boolean>) =>
  ({ offset }: ScrollReport): void =>
    covered.set(offset.y + untracked(topInset) > NAME_COVERED);

/** `Page` 给内容的环境。 */
interface PageFrame {
  readonly scroller: Scroller;
  readonly header: () => JSX.Element;
  readonly topInset: () => number;
  readonly bottomInset: () => number;
  readonly scrollbarInset: () => { top: number; bottom: number };
  /** 列表铺满整页、从标题栏与操作区下面穿过时，两头要让开的高度；没有时列表自己在末尾留白。 */
  readonly contentInset?: () => Partial<Edges>;
  /** 页面里装上一个自带滚动的列表，在它的组件体内调用。 */
  readonly onList?: () => void;
  /** 滚动时调用；页面不需要时为 undefined。 */
  readonly onScroll: () => ((event: ScrollReport) => void) | undefined;
}

export const PageFrameContext = context<PageFrame | null>(null);

type Rows<T> = readonly T[] | ReadonlyListSource<T>;

export interface PageListProps<T> {
  readonly each: Rows<T>;
  readonly keyExtractor: (row: T) => string;
  readonly contentStyle: { paddingBottom: number };
  readonly contentInset: Partial<Edges> | undefined;
  readonly scrollValue: AnimatedValue;
  readonly stickyHeaderOffset: number;
  readonly scrollbarInset: { top: number; bottom: number };
  readonly contentOffset: { y: number } | undefined;
  readonly scrollEventThrottle: number;
  readonly onScroll: ((event: ScrollReport) => void) | undefined;
  readonly onScrollDragStart: () => void;
  readonly onScrollEnd: (event: { offset: { y: number } }) => void;
  readonly ref: (list: ListRef) => void;
}

export interface PageScroll<T> {
  /** 展开到 `List`：`<List {...page.list} header={page.header()} …>`。给出行与键，接上标题栏、吸顶位置、滚动条与滚动位置。 */
  list: PageListProps<T>;
  /** 大标题、主机标签与横幅；放进 `List` 的 `header`（只调用一次）。 */
  header: () => JSX.Element;
  /** 标题栏盖住内容的高度。 */
  topInset: () => number;
  /** 底部操作区、底部栏或安全区盖住内容的高度，含留白。 */
  bottomInset: () => number;
  /** 滚回顶部。 */
  toTop: () => void;
}

export interface PageScrollOptions {
  /** 默认 true。自己决定从哪里开始的列表（如跟着末尾）传 false。 */
  restore?: boolean;
}

/**
 * `scroll={false}` 的页面里，自带滚动的 `List` 用它接上标题栏。在组件体内调用。
 * `rows` 是响应式的全部行；视图重建后按 `keyOf` 找回停下时的那一行。
 */
export function usePageScroll<T>(rows: () => readonly T[], keyOf: (row: T) => string, options?: PageScrollOptions): PageScroll<T>;
export function usePageScroll<T>(rows: () => ReadonlyListSource<T>, keyOf: (row: T) => string, options?: PageScrollOptions): PageScroll<T>;
export function usePageScroll<T>(rows: () => Rows<T>, keyOf: (row: T) => string, options: PageScrollOptions = {}): PageScroll<T> {
  const frame = PageFrameContext();
  if (!frame) throw new Error("usePageScroll 只能在 Page 内使用");
  const { scroller, header, topInset, bottomInset, contentInset, scrollbarInset } = frame;
  frame.onList?.();
  const { memory } = scroller;
  const list = signal<ListRef | null>(null);

  const anchor = options.restore === false ? null : memory.row;
  let waiting = anchor !== null;
  // 行还没取到时列表从头显示，标题栏也按顶部画。
  if (waiting && untracked(rows).length === 0) scroller.value.set(0);
  effect(() => {
    const node = list();
    // 等待期间用户滚动过，或要求回到顶部：不再打断。
    if (node === null || anchor === null || !waiting || memory.row !== anchor) return;
    const all = rows();
    if (all.length === 0) return;
    waiting = false;
    node.scrollToIndex({ index: findRow(all, keyOf, anchor), viewOffset: -anchor.offset, animated: false });
  });

  return {
    header,
    topInset,
    bottomInset,
    toTop: () => scroller.toTop(),
    list: {
      get each() {
        return rows();
      },
      keyExtractor: keyOf,
      get contentStyle() {
        return { paddingBottom: contentInset ? 0 : bottomInset() };
      },
      get contentInset() {
        return contentInset?.();
      },
      scrollValue: scroller.value,
      get stickyHeaderOffset() {
        return topInset();
      },
      get scrollbarInset() {
        return scrollbarInset();
      },
      contentOffset: options.restore === false || anchor !== null ? undefined : scroller.start,
      scrollEventThrottle: SCROLL_REPORT_MS,
      get onScroll() {
        return frame.onScroll();
      },
      onScrollDragStart: () => {
        waiting = false;
        scroller.onDragStart();
      },
      onScrollEnd: ({ offset }) => {
        if (!scroller.onRest(offset.y)) return;
        const all = rows();
        void list()
          ?.measureScrollPosition()
          .then((position) => {
            // 停在列表头里时按点数恢复：头里的内容不随行变。
            if (position === null || position.offset < 0 || position.index >= all.length) return;
            const row = all.at(position.index);
            if (row !== undefined) memory.row = { key: keyOf(row), ...position };
          });
      },
      ref: (node) => {
        scroller.attach(node);
        list.set(node);
      },
    },
  };
}

/** 行没有增减时还在原来的下标，先看那里；已经没有这一行时停在原来的下标。 */
function findRow<T>(rows: Rows<T>, keyOf: (row: T) => string, anchor: RowAnchor): number {
  const matches = (index: number) => {
    const row = rows.at(index);
    return row !== undefined && keyOf(row) === anchor.key;
  };
  if (anchor.index < rows.length && matches(anchor.index)) return anchor.index;
  for (let index = 0; index < rows.length; index += 1) {
    if (matches(index)) return index;
  }
  return Math.min(anchor.index, rows.length - 1);
}
