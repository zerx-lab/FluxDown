// 滑块状态（gpui 的 SliderState）：拖动直接写状态，不经脚本。
import { signal } from "nsh";
import type { Listener } from "../../element";
import { RetainedState } from "./common";

export type SliderValue = number | [number, number];

export interface SliderOptions {
  min?: number;
  max?: number;
  step?: number;
  scale?: "linear" | "logarithmic";
  value?: SliderValue;
}

function finite(value: unknown, name: string): number {
  if (typeof value !== "number" || !Number.isFinite(value) || Math.abs(value) > 3.4e38)
    throw new RangeError(`${name} does not fit the native slider number range`);
  return value;
}

export class SliderState extends RetainedState<"change" | "release"> {
  private readonly current;
  readonly min: number;
  readonly max: number;
  readonly step: number;
  readonly scale: "linear" | "logarithmic";

  constructor(options: SliderOptions = {}) {
    super("slider state", ["change", "release"]);
    this.min = finite(options.min ?? 0, "SliderState.new min");
    this.max = finite(options.max ?? 100, "SliderState.new max");
    this.step = finite(options.step ?? 1, "SliderState.new step");
    this.scale = options.scale ?? "linear";
    if (this.scale !== "linear" && this.scale !== "logarithmic") throw new TypeError('SliderState.new scale must be "linear" or "logarithmic"');
    if (!(this.max > this.min && this.step > 0 && (this.scale === "linear" || this.min > 0)))
      throw new TypeError(
        "SliderState.new needs a finite min below its max and a positive step, and a logarithmic scale needs a min above zero",
      );
    this.current = signal<SliderValue>(this.clamp(options.value ?? this.min, "SliderState.new value"));
  }

  private clamp(value: unknown, api: string): SliderValue {
    const one = (v: unknown) => Math.min(this.max, Math.max(this.min, finite(v, api)));
    if (typeof value === "number") return one(value);
    if (Array.isArray(value) && value.length === 2) return [one(value[0]), one(value[1])];
    throw new TypeError(`${api} expects a number, or a pair [start, end]`);
  }

  value(): SliderValue {
    this.live();
    const value = this.current();
    return Array.isArray(value) ? [value[0], value[1]] : value;
  }
  set_value(next: SliderValue): void {
    this.live();
    this.current.set(this.clamp(next, "set_value(value)"));
  }
  min_value(): number {
    this.live();
    return this.min;
  }
  max_value(): number {
    this.live();
    return this.max;
  }
  step_value(): number {
    this.live();
    return this.step;
  }
  on(event: "change" | "release", handler: Listener): boolean {
    return this.subscribe(event, handler);
  }

  /** 拖动或键盘改值（渲染器调用）。 */
  drag(value: SliderValue): void {
    this.current.set(value);
    this.dispatch("change", this.value());
  }
  commit(value: SliderValue): void {
    this.current.set(value);
    this.dispatch("release", this.value());
  }
}

/** gpui-component 的 `SliderState(initial_value?)`：固定 0..=100。 */
export function componentSliderState(initial?: unknown): SliderState {
  if (initial !== undefined && initial !== null && (typeof initial !== "number" || !(initial >= 0 && initial <= 100)))
    throw new TypeError("SliderState initial_value expects 0 through 100");
  return new SliderState({ value: (initial as number | undefined) ?? 0 });
}
