// 文本状态（gpui 的 InputState），gpui-base 与 gpui-component 共用。
import { type InputRef, signal } from "nsh";
import { emitTo } from "../render/events";
import type { Listener } from "../element";
import type { ViewEntity } from "../view";

export type InputEvent = "change" | "submit" | "focus" | "blur";
const EVENTS: Readonly<Record<InputEvent, true>> = { change: true, submit: true, focus: true, blur: true };

export interface InputRange {
  start: number;
  end: number;
}

export interface InputOptions {
  placeholder?: string;
  value?: string;
}

/** 行内标记；区间是 UTF-16 偏移（即 JS 下标）。 */
export interface InlineTokenSpan {
  range: InputRange;
  token: { id: string; text: string; label: string };
}

const TOKEN_ERRORS = {
  range: "token range is outside the document or empty",
  boundary: "token range splits a Unicode grapheme",
  token: "token requires a nonempty ID, text and label without control characters",
  overlap: "token ranges overlap",
  mismatch: "token text does not match its range or input normalization",
};

function token(value: unknown): InlineTokenSpan["token"] {
  const { id, text, label = text } = (value ?? {}) as Partial<InlineTokenSpan["token"]>;
  const valid = (part: unknown) => typeof part === "string" && part !== "" && !/[\u0000-\u001f\u007f-\u009f\u2028\u2029]/.test(part);
  if (typeof id !== "string" || !id.trim() || !valid(text) || !valid(label)) throw new TypeError(TOKEN_ERRORS.token);
  return { id, text: text!, label: label! };
}

/** 区间在 `text` 里、非空，且不切开代理对。 */
function checkRange(text: string, range: InputRange): void {
  const { start, end } = range ?? {};
  if (!Number.isInteger(start) || !Number.isInteger(end) || start < 0 || end <= start || end > text.length) throw new TypeError(TOKEN_ERRORS.range);
  for (const at of [start, end])
    if (at > 0 && at < text.length && text.charCodeAt(at) >= 0xdc00 && text.charCodeAt(at) <= 0xdfff) throw new TypeError(TOKEN_ERRORS.boundary);
}

/** `[start, oldEnd)` 换成长 `delta` 倍差的内容后：碰到的标记整个去掉，后面的平移。 */
function remap(spans: InlineTokenSpan[], start: number, oldEnd: number, delta: number): InlineTokenSpan[] {
  return spans.flatMap((span) => {
    if (span.range.end <= start) return [span];
    if (span.range.start >= oldEnd) return [{ token: span.token, range: { start: span.range.start + delta, end: span.range.end + delta } }];
    return [];
  });
}

export class InputState {
  readonly text = signal("");
  readonly masked = signal(false);
  readonly loading = signal(false);
  readonly placeholder: string;
  private listeners: Partial<Record<InputEvent, Listener[]>> = {};
  private selection: InputRange | null = null;
  private released = false;
  /** `step` 默认 1；`set_step(null)` 放弃内建步进（NumberInput 改发 `on_step`）。信号：步进按钮到边界即禁用。 */
  readonly bounds = signal<{ min: number | null; max: number | null; step: number | null }>({ min: null, max: null, step: 1 });
  /** 渲染器挂载时记录，事件回调的 `cx.notify` 指向它。 */
  owner: ViewEntity | null = null;
  private field: InputRef | undefined;
  /** 标记及其对应的文字版本；文字被直接改写（用户输入）时按前后缀差异补算。 */
  private marks: InlineTokenSpan[] = [];
  private marked = "";

  constructor(options: InputOptions = {}) {
    this.placeholder = options.placeholder ?? "";
    this.text.set(options.value ?? "");
    this.marked = options.value ?? "";
  }

  get ref(): InputRef | undefined {
    return this.field;
  }
  /** 渲染器挂载输入框时接上；之前或上次挂载时的选区随状态保留。 */
  set ref(field: InputRef | undefined) {
    this.field = field;
    if (field && this.selection) field.setSelection(this.selection.start, this.selection.end);
  }

  private syncMarks(): InlineTokenSpan[] {
    const text = this.text();
    if (text !== this.marked) {
      const before = this.marked;
      const limit = Math.min(before.length, text.length);
      let head = 0;
      while (head < limit && before[head] === text[head]) head++;
      let tail = 0;
      while (tail < limit - head && before[before.length - 1 - tail] === text[text.length - 1 - tail]) tail++;
      this.marks = remap(this.marks, head, before.length - tail, text.length - before.length);
      this.marked = text;
    }
    return this.marks;
  }

  /** 用户或脚本改写整段文字。 */
  edit(value: string): void {
    this.syncMarks();
    this.text.set(value);
    this.syncMarks();
  }

  private live(): void {
    if (this.released) throw new Error("this InputState was released");
  }
  value(): string {
    this.live();
    return this.text();
  }
  set_value(next: string | { text: string; tokens?: unknown }): void {
    this.live();
    const value = typeof next === "string" ? next : next?.text;
    if (typeof value !== "string") throw new TypeError("set_value(next) expects a string or { text, tokens }");
    let marks: InlineTokenSpan[] = [];
    if (typeof next !== "string") {
      if (!Array.isArray(next.tokens)) throw new TypeError("content.tokens must be an array");
      marks = (next.tokens as InlineTokenSpan[])
        .map((span) => {
          const made = token(span?.token);
          checkRange(value, span.range);
          if (value.slice(span.range.start, span.range.end) !== made.text) throw new TypeError(TOKEN_ERRORS.mismatch);
          return { range: { start: span.range.start, end: span.range.end }, token: made };
        })
        .sort((a, b) => a.range.start - b.range.start);
      if (marks.some((span, i) => i > 0 && marks[i - 1]!.range.end > span.range.start)) throw new TypeError(TOKEN_ERRORS.overlap);
    }
    this.selection = null;
    this.marks = marks;
    this.marked = value;
    this.text.set(value);
  }
  content(): { text: string; tokens: InlineTokenSpan[] } {
    return { text: this.value(), tokens: this.tokens() };
  }
  tokens(): InlineTokenSpan[] {
    this.live();
    return this.syncMarks().map((span) => ({ range: { ...span.range }, token: { ...span.token } }));
  }
  selected_range(): InputRange {
    const length = this.value().length;
    return this.selection ? { ...this.selection } : { start: length, end: length };
  }
  set_selected_range(range: InputRange): void {
    const length = this.value().length;
    if (!Number.isInteger(range?.start) || !Number.isInteger(range?.end) || range.start < 0 || range.end < range.start || range.end > length)
      throw new TypeError("set_selected_range(range) needs 0 <= start <= end <= the text length");
    this.moveSelection(range.start, range.end);
  }
  /** 改选区并同步真实光标（命令排在本轮文字更新之后）。 */
  private moveSelection(start: number, end: number): void {
    this.selection = { start, end };
    this.field?.setSelection(start, end);
  }
  replace(text: string): void {
    this.splice(this.selected_range(), text);
    this.emit("change");
  }
  private splice({ start, end }: InputRange, text: string): void {
    const value = this.value();
    const next = value.slice(0, start) + text + value.slice(end);
    this.marks = remap(this.syncMarks(), start, end, text.length - (end - start));
    this.marked = next;
    this.text.set(next);
    this.moveSelection(start + text.length, start + text.length);
  }
  /** 行内标记不能画成内嵌元素（按纯文字显示），但 `tokens()` / `content()` 返回它们。 */
  replace_with_token(value: unknown): void {
    this.replace_range_with_token(this.selected_range(), value);
  }
  replace_range_with_token(range: InputRange, value: unknown): void {
    const made = token(value);
    const { start, end } = range;
    this.set_selected_range(range);
    this.splice({ start, end }, made.text);
    this.marks = [...this.marks, { range: { start, end: start + made.text.length }, token: made }].sort((a, b) => a.range.start - b.range.start);
    this.emit("change");
  }
  on(event: InputEvent, handler: Listener): boolean {
    this.live();
    if (!EVENTS[event]) throw new TypeError(`on(event, handler) supports change, submit, focus or blur; got ${JSON.stringify(event)}`);
    if (typeof handler !== "function") throw new TypeError("on(event, handler) expects a function");
    (this.listeners[event] ??= []).push(handler);
    return true;
  }
  set_step(step: number | null): void {
    this.bounds.update((bounds) => ({ ...bounds, step }));
  }
  set_min(min: number | null): void {
    this.bounds.update((bounds) => ({ ...bounds, min }));
  }
  set_max(max: number | null): void {
    this.bounds.update((bounds) => ({ ...bounds, max }));
  }
  /** 数字输入的增减，钳在 `set_min` / `set_max` 之间；没有内建步进（`step` 为 null）时返回 false 且不改值。 */
  step_by(direction: 1 | -1): boolean {
    const { min, max, step } = this.bounds();
    if (step === null) return false;
    const current = Number(this.value()) || 0;
    // 按步长与现值里较多的小数位修正浮点误差。
    const digits = Math.min(100, Math.max(...[step, current].map((n) => String(n).split(".")[1]?.length ?? 0)));
    let next = Number((current + direction * step).toFixed(digits));
    if (min !== null) next = Math.max(next, min);
    if (max !== null) next = Math.min(next, max);
    if (next !== current) {
      this.edit(String(next));
      this.emit("change");
    }
    return true;
  }
  set_masked(masked: boolean): void {
    this.masked.set(masked);
  }
  set_loading(loading: boolean): void {
    this.loading.set(loading);
  }
  focus(): void {
    this.ref?.focus();
  }
  select(start: number, end: number): void {
    this.selection = { start, end };
  }
  release(): boolean {
    if (this.released) return false;
    this.released = true;
    this.listeners = {};
    return true;
  }

  emit(event: InputEvent, extra?: object): void {
    const payload = { value: this.text(), ...extra };
    for (const handler of this.listeners[event] ?? []) emitTo(this.owner, `InputState.on("${event}")`, handler, payload);
  }
}
