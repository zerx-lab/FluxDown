// `TextareaState`：InputState 加上多行的行数、自动增高、换行与回车提交设置。
import { signal } from "nsh";
import { InputState } from "../input_state";
import { boolean, integer } from "./common";

export interface TextareaOptions {
  placeholder?: string;
  value?: string;
  rows?: number;
}

export class TextareaState extends InputState {
  readonly rows = signal<number | null>(null);
  readonly grow = signal<{ min: number; max: number } | null>(null);
  readonly submitOnEnter = signal(false);
  softWrap = true;

  constructor(options: TextareaOptions = {}) {
    super(options);
    if (options.rows !== undefined) this.rows.set(integer(options.rows, "TextareaState rows"));
  }

  set_rows(rows: number): void {
    this.value();
    this.grow.set(null);
    this.rows.set(integer(rows, "set_rows(rows)"));
  }
  set_auto_grow(minRows: number, maxRows: number): void {
    this.value();
    const min = integer(minRows, "set_auto_grow(min_rows, max_rows)");
    const max = integer(maxRows, "set_auto_grow(min_rows, max_rows)");
    if (max < min) throw new TypeError("set_auto_grow(min_rows, max_rows) needs min_rows <= max_rows");
    this.grow.set({ min, max });
  }
  set_soft_wrap(wrap: boolean): void {
    this.value();
    this.softWrap = boolean(wrap, "set_soft_wrap(wrap)");
  }
  set_submit_on_enter(submit: boolean): void {
    this.value();
    this.submitOnEnter.set(boolean(submit, "set_submit_on_enter(submit)"));
  }
}
