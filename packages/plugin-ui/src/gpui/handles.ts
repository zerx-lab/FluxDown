// 脚本持有的保留句柄：焦点、虚拟列表滚动位置、子视图实体。
import { signal, type ListRef, type ViewRef } from "nsh";

export class FocusHandle {
  private ref: ViewRef | undefined;
  private pending = false;
  private released = false;
  readonly focused = signal(false);

  /** 渲染器挂载元素时接上；先调过 `focus()` 的在此兑现。 */
  attach(ref: ViewRef): void {
    this.ref = ref;
    if (this.pending) {
      this.pending = false;
      ref.focus();
    }
  }
  focus(): void {
    if (this.released) throw new Error("this FocusHandle was released");
    if (this.ref) this.ref.focus();
    else this.pending = true;
  }
  is_focused(): boolean {
    return this.focused();
  }
  release(): boolean {
    if (this.released) return false;
    this.released = true;
    this.ref = undefined;
    return true;
  }
}

/** 第 `index` 项沿滚动轴的起止；没有这一项返回 undefined。 */
export type ItemSpan = (index: number) => readonly [number, number] | undefined;

interface TrackedList {
  ref: ListRef;
  span: ItemSpan;
  horizontal: boolean;
}

export class VirtualListScrollHandle {
  private view: TrackedList | undefined;
  /** 还没执行的滚动请求；后一个覆盖前一个。 */
  private request: { index: number; center: boolean } | "bottom" | undefined;
  private released = false;
  /**
   * 最后一次布局与滚动的结果，由列表渲染器回填。列表卸载后保留：gpui 的偏移存在句柄里，
   * 重挂回到原处，卸载期间读到的也是它。
   */
  metrics = { x: 0, y: 0, width: 0, height: 0, contentWidth: 0, contentHeight: 0 };

  static new(): VirtualListScrollHandle {
    return new VirtualListScrollHandle();
  }
  /** 虚拟列表挂载时接上：放回原来的偏移，再执行挂起的请求。返回摘下它的函数。 */
  attach(ref: ListRef, span: ItemSpan, horizontal: boolean): () => void {
    const view = { ref, span, horizontal };
    this.view = view;
    const { x, y } = this.metrics;
    if (x || y) ref.scrollTo({ x, y, animated: false });
    this.apply();
    return () => {
      if (this.view === view) this.view = undefined;
    };
  }
  /** 视口尺寸要等第一次布局，在那之前挂起的 `scroll_to_item` 这时执行。 */
  resized(width: number, height: number): void {
    this.metrics.width = width;
    this.metrics.height = height;
    this.apply();
  }
  scroll_to_item(index: number, strategy = "top"): void {
    if (!Number.isInteger(index) || index < 0) throw new TypeError("scroll_to_item(index) needs a whole, non-negative index");
    if (strategy !== "top" && strategy !== "center") throw new TypeError(`unknown scroll strategy \`${strategy}\`; expected top or center`);
    this.schedule({ index, center: strategy === "center" });
  }
  scroll_to_bottom(): void {
    this.schedule("bottom");
  }
  /** 原生在下次布局时执行：同一段脚本里刚改的数据要先渲染出来。 */
  private schedule(request: NonNullable<VirtualListScrollHandle["request"]>): void {
    this.request = request;
    queueMicrotask(() => this.apply());
  }
  private apply(): void {
    const { view, request, metrics } = this;
    if (!view || !request) return;
    if (request === "bottom") view.ref.scrollToEnd({ animated: false });
    else {
      const extent = view.horizontal ? metrics.width : metrics.height;
      if (!extent) return;
      const span = view.span(request.index);
      if (span) {
        const offset = view.horizontal ? metrics.x : metrics.y;
        // `top` 是就近露出：已经整项可见时不动，在视口之后时贴末端。
        const viewPosition = request.center ? 0.5 : span[0] < offset ? 0 : span[1] > offset + extent ? 1 : undefined;
        if (viewPosition !== undefined) view.ref.scrollToIndex({ index: request.index, viewPosition, animated: false });
      }
    }
    this.request = undefined;
  }
  offset(): { x: number; y: number } {
    // gpui 的滚动偏移向下滚时为负。
    return { x: 0 - this.metrics.x, y: 0 - this.metrics.y };
  }
  content_size(): { width: number; height: number } {
    return { width: this.metrics.contentWidth, height: this.metrics.contentHeight };
  }
  viewport_size(): { width: number; height: number } {
    return { width: this.metrics.width, height: this.metrics.height };
  }
  release(): boolean {
    if (this.released) return false;
    this.released = true;
    this.view = undefined;
    this.request = undefined;
    return true;
  }
}

/** `cx.new(Class, props)` 返回的实体：实现在 `view.ts`。 */
export abstract class Entity {
  /** `release()` 已调用（含排队中），或创建失败。 */
  abstract readonly gone: boolean;
  abstract set_props(props?: Record<string, unknown>): void;
  abstract release(): boolean;
}

export const isFocusHandle = (value: unknown): value is FocusHandle => value instanceof FocusHandle;
export const isScrollHandle = (value: unknown): value is VirtualListScrollHandle => value instanceof VirtualListScrollHandle;
export const isEntity = (value: unknown): value is Entity => value instanceof Entity;
