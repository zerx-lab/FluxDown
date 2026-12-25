// 全局面板的队列：同时最多显示一个，前一个退场后才显示下一个。
import type { Signal } from "nsh";
import { signal, untracked } from "nsh";
import { session } from "../store";
import type { HostSession } from "../store/hostSession";
import type { Sheet } from "./routes";
import { createUnsaved, forfeit, type Leavable, leaveThen } from "./unsaved";

export interface SheetEntry extends Leavable {
  readonly key: number;
  readonly sheet: Sheet;
  /** 要求打开时的主机；参数里的编号都是它的。 */
  readonly session: HostSession;
  readonly open: Signal<boolean>;
  /** 已经打开过；还没打开就关闭的面板没有退场动画。 */
  shown: boolean;
  /** 退场之后调用一次。 */
  readonly onExited?: () => void;
}

let nextKey = 0;
const queue = signal<readonly SheetEntry[]>([]);

/** 正在显示（含正在退场）的面板。 */
export const currentSheet = (): SheetEntry | null => queue()[0] ?? null;

/** 有全局面板在显示，含正在退场的；页面自己放的 `Sheet` 不算。 */
export const sheetShown = (): boolean => currentSheet() !== null;

/** `last` 排在全部面板之后；`next` 紧跟正在显示的那一个，排在其他等待的之前。 */
export function presentSheet(sheet: Sheet, onExited?: () => void, position: "last" | "next" = "last"): SheetEntry {
  nextKey += 1;
  const entry: SheetEntry = {
    key: nextKey,
    sheet,
    session: untracked(() => session.current()),
    open: signal(false),
    shown: false,
    onExited,
    unsaved: createUnsaved(),
  };
  queue.update((entries) => {
    const index = position === "last" ? entries.length : entries[0]?.shown ? 1 : 0;
    return entries.toSpliced(index, 0, entry);
  });
  return entry;
}

/** 承载视图装好之后调用，这样才有进场动画。 */
export function sheetMounted(entry: SheetEntry): void {
  entry.shown = true;
  entry.open.set(true);
}

/** 立即关闭，不询问：内容已经保存，或用户同意放弃。 */
export function dismissSheet(entry: SheetEntry | null = untracked(currentSheet)): void {
  if (entry === null) return;
  // 退场要一会儿，期间不能再问它。
  entry.unsaved.set([]);
  if (entry.shown) entry.open.set(false);
  else sheetExited(entry);
}

/** 用户离开这个面板，有没保存的内容先问；关掉之后执行 `then`。没有面板时直接执行。 */
export function leaveSheet(entry: SheetEntry | null, then?: () => void): void {
  leaveThen(
    () => (entry === null ? [] : [entry]),
    () => {
      dismissSheet(entry);
      then?.();
    },
  );
}

/**
 * 换主机后关闭符合条件的面板。
 * 从队尾开始取消，它们不会因为前一个关闭而轮到显示。
 */
export function closeSheets(matches: (entry: SheetEntry) => boolean): void {
  for (const entry of untracked(queue).filter(matches).reverse()) {
    forfeit(entry);
    dismissSheet(entry);
  }
}

export function sheetExited(entry: SheetEntry): void {
  if (!untracked(queue).includes(entry)) return;
  queue.update((entries) => entries.filter((other) => other !== entry));
  entry.onExited?.();
}
