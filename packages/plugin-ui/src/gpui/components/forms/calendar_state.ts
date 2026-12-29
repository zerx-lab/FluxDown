// `CalendarState`（月份网格与选中日期）、`DatePickerState`、`TimeFieldState`、`ColorPickerState`。
import { signal } from "nsh";
import type { Listener } from "../../element";
import { phase } from "../../scope";
import { RetainedState } from "./common";

/** 一天、`[起, 止]` 区间或空；日期是 `YYYY-MM-DD`。 */
export type CalendarDate = string | [string | null, string | null] | null;

const iso = (time: number) => new Date(time).toISOString().slice(0, 10);

/** 日历视图停在哪个月。 */
export interface Month {
  year: number;
  month: number;
}

const monthOf = (date: string): Month => ({ year: Number(date.slice(0, 4)), month: Number(date.slice(5, 7)) });

const thisMonth = (): Month => {
  const now = new Date();
  return { year: now.getFullYear(), month: now.getMonth() + 1 };
};

function isDate(value: unknown): value is string {
  if (typeof value !== "string" || !/^\d{4}-\d{2}-\d{2}$/.test(value)) return false;
  const time = Date.parse(`${value}T00:00:00Z`);
  return !Number.isNaN(time) && iso(time) === value;
}

function date(value: unknown): CalendarDate {
  if (value === null || isDate(value)) return value;
  if (Array.isArray(value) && value.length === 2 && value.every((v) => v === null || isDate(v))) return [value[0], value[1]];
  throw new TypeError('set_value(next) expects a "YYYY-MM-DD" date, a [start, end] pair, or null');
}

export class CalendarState extends RetainedState<"change"> {
  private readonly selected = signal<CalendarDate>(null);
  /** 当前视图月份;日历内翻月由渲染器写回。 */
  readonly shown = signal(thisMonth());
  private readonly created: string;

  constructor() {
    super("calendar state", ["change"]);
    const now = new Date();
    this.created = iso(Date.UTC(now.getFullYear(), now.getMonth(), now.getDate()));
  }

  /** 一个月的周（周日开头），首尾周带邻月日期。 */
  month_days(): string[][][] {
    this.live();
    const { year, month } = this.shown();
    const first = Date.UTC(year, month - 1, 1);
    const last = Date.UTC(year, month, 0);
    const weeks: string[][] = [];
    for (let day = first - new Date(first).getUTCDay() * 86_400_000; day <= last; day += 7 * 86_400_000)
      weeks.push(Array.from({ length: 7 }, (_, i) => iso(day + i * 86_400_000)));
    return [weeks];
  }
  year(): number {
    this.live();
    return this.shown().year;
  }
  month(): number {
    this.live();
    return this.shown().month;
  }
  today(): string {
    this.live();
    return this.created;
  }
  value(): CalendarDate {
    this.live();
    const value = this.selected();
    return Array.isArray(value) ? [value[0], value[1]] : value;
  }
  set_value(next: CalendarDate): void {
    this.live();
    this.apply(date(next));
  }
  private apply(next: CalendarDate): void {
    this.selected.set(next);
    const start = Array.isArray(next) ? next[0] : next;
    if (start) this.shown.set(monthOf(start));
  }
  private turn(by: 1 | -1, api: string): void {
    this.live();
    if (phase() === "render") throw new TypeError(`${api} is not allowed during render`);
    const { year, month } = this.shown();
    const next = new Date(Date.UTC(year, month - 1 + by, 1));
    this.shown.set({ year: next.getUTCFullYear(), month: next.getUTCMonth() + 1 });
  }
  next_month(): void {
    this.turn(1, "next_month()");
  }
  prev_month(): void {
    this.turn(-1, "prev_month()");
  }
  /** 重复订阅取后一个。 */
  on(event: "change", handler: Listener): boolean {
    return this.subscribe(event, handler, true);
  }

  /** 用户在日历上选中（渲染器调用）。 */
  pick(next: CalendarDate): void {
    this.apply(next);
    this.dispatch("change", this.value());
  }
  /** 区间选了起点：值变了，但原生凑成完整区间才发 `change`。 */
  start(next: CalendarDate): void {
    this.apply(next);
  }
}

/** gpui-component 的选择器状态只供控件持有，脚本只能释放。 */
export class DatePickerState extends RetainedState {
  readonly picked = signal<string | null>(null);
  /** 浮层日历停在哪个月：原生的 `CalendarState` 随状态保留，重新打开停在原处。 */
  readonly shown = signal(thisMonth());
  constructor() {
    super("DatePickerState", []);
  }
  /** 浮层里选日期或清空（渲染器调用）；清空不挪月份。 */
  pick(next: string | null): void {
    this.picked.set(next);
    if (next) this.shown.set(monthOf(next));
  }
}

export class TimeFieldState extends RetainedState {
  readonly picked = signal("00:00");
  constructor() {
    super("TimeFieldState", []);
  }
}

export class ColorPickerState extends RetainedState {
  readonly picked = signal<string | null>(null);
  constructor() {
    super("ColorPickerState", []);
  }
}
