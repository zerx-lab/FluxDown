// 连续取值与小步增减：滑杆、步进器。
import type { JSX } from "nsh";
import { cleanup, signal, untracked, View } from "nsh";
import { Slider as BaseSlider } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { IconButton } from "./Button";
import { hasSystemControl, SystemSlider, SystemStepper } from "./ios/controls";
import { stepBy } from "./range";
import { uiStrings } from "./strings";
import { Text } from "./Text";

export interface SliderProps {
  value: number;
  /** 拖动过程中的每个新值。 */
  onChange: (value: number) => void;
  /** 松手时的最终值；写设置、发请求放在这里。 */
  onChangeEnd?: (value: number) => void;
  min?: number;
  max?: number;
  step?: number;
  /** 跨数量级的取值（限速）用 `logarithmic`，此时 `min` 必须大于 0。 */
  scale?: "linear" | "logarithmic";
  /** 读屏名称。 */
  accessibilityLabel: string;
  disabled?: boolean;
  testID?: string;
}

const single = (value: number | [number, number]): number => (typeof value === "number" ? value : value[1]);

export function Slider(props: SliderProps): JSX.Element {
  if (hasSystemControl("slider")) return <SystemSlider {...props} />;
  return (
    <BaseSlider
      value={props.value}
      onChange={({ value }) => props.onChange(single(value))}
      onChangeEnd={({ value }) => props.onChangeEnd?.(single(value))}
      min={props.min ?? 0}
      max={props.max ?? 100}
      step={props.step ?? 1}
      scale={props.scale ?? "linear"}
      disabled={props.disabled}
      accessibilityLabel={props.accessibilityLabel}
      testID={props.testID}
      class="self-stretch disabled:opacity-40"
      trackClass="h-12 justify-center px-3"
      indicatorClass="h-1.5 rounded-full bg-muted-foreground/40"
      rangeClass="h-full rounded-full bg-primary"
      thumbClass="size-6 rounded-full border-2 border-primary bg-card shadow-sm transition-transform duration-120 ease-out active:scale-125 motion-reduce:active:scale-100"
    />
  );
}

export interface StepperProps {
  value: number;
  onChange: (value: number) => void;
  min?: number;
  max?: number;
  step?: number;
  /** 数值的显示方式，如「不限」。 */
  format?: (value: number) => string;
  /** 读屏名称：在调什么。 */
  accessibilityLabel: string;
  disabled?: boolean;
}

/** 按住多久开始连续增减，之后每步间隔多久（毫秒）。 */
const REPEAT_DELAY = 400;
const REPEAT_EVERY = 90;

/** 按住会连续增减，松手才算改完，中间的值只显示；与 iOS 的步进器一致。 */
export function Stepper(props: StepperProps): JSX.Element {
  if (hasSystemControl("stepper")) return <SystemStepper {...props} />;
  const min = () => props.min ?? 0;
  const max = () => props.max ?? Number.POSITIVE_INFINITY;
  /** 按住期间显示的值。 */
  const held = signal<number | null>(null);
  const text = () => {
    const shown = held() ?? props.value;
    return props.format ? props.format(shown) : String(shown);
  };
  const next = (from: number, direction: 1 | -1) => stepBy({ min: min(), max: max(), step: props.step ?? 1 }, from, direction);
  const move = (direction: 1 | -1) => {
    // 连续增减过的这次按下已经在松开时保存。
    if (repeated) return;
    const value = next(props.value, direction);
    if (value === props.value) return;
    Haptics.selection();
    props.onChange(value);
  };
  let timer: number | undefined;
  let repeated = false;
  const repeat = (direction: 1 | -1) => {
    const from = untracked(() => held() ?? props.value);
    const value = untracked(() => next(from, direction));
    if (value === from) return;
    repeated = true;
    held.set(value);
    Haptics.selection();
    timer = setTimeout(() => repeat(direction), REPEAT_EVERY);
  };
  const press = (direction: 1 | -1) => {
    clearTimeout(timer);
    repeated = false;
    timer = setTimeout(() => repeat(direction), REPEAT_DELAY);
  };
  const release = () => {
    clearTimeout(timer);
    const value = untracked(held);
    held.set(null);
    if (value !== null && value !== untracked(() => props.value)) props.onChange(value);
  };
  cleanup(() => clearTimeout(timer));
  return (
    <View class="shrink-0 flex-row items-center rounded-control bg-muted">
      <IconButton
        icon="minus"
        label={`${uiStrings().decrease} ${props.accessibilityLabel}`}
        disabled={props.disabled || props.value <= min()}
        onPress={() => move(-1)}
        onPressDown={() => press(-1)}
        onPressUp={release}
      />
      <View class="min-w-10 items-center" accessible accessibilityLabel={`${props.accessibilityLabel} ${text()}`} accessibilityLiveRegion="polite">
        <Text weight="medium" numeric lines={1}>
          {text()}
        </Text>
      </View>
      <IconButton
        icon="plus"
        label={`${uiStrings().increase} ${props.accessibilityLabel}`}
        disabled={props.disabled || props.value >= max()}
        onPress={() => move(1)}
        onPressDown={() => press(1)}
        onPressUp={release}
      />
    </View>
  );
}
