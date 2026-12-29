// iOS 外壳注册的系统控件（CONTRACT §3.12）。外壳没有注册的由公共组件自绘，不会空白。
import type { JSX, NativeComponentRef } from "nsh";
import { fontScale, nativeComponent, signal, token, untracked, View } from "nsh";
import type { SliderProps, StepperProps } from "../adjust";
import { isLargeText } from "../env";
import { pageBy, positionOf, type SliderRange, stepBy, valueAt } from "../range";
import type { SegmentedProps } from "../Segmented";
import { Text } from "../Text";

export type SystemControl = "switch" | "segmented" | "slider" | "stepper" | "time";

let registered: ReadonlySet<string> = new Set();

/** 外壳注册了哪些系统控件；启动时在显示界面之前说明一次。 */
export function setSystemControls(names: readonly string[]): void {
  registered = new Set(names);
}

export const hasSystemControl = (name: SystemControl): boolean => registered.has(name);

// 控件的大小由外壳量好再报来，各处的 `min-*` 只在那之前占位，都不大于真实大小。

/**
 * 用户操作之后，控件已经自己显示了新值。界面处理完再用 `show` 送回此刻的值：
 * 没有采纳（先弹确认、保存失败）时控件回到原处。
 */
function createOwner<P>(read: () => Partial<P>) {
  let view: NativeComponentRef | undefined;
  return {
    ref: (node: NativeComponentRef): void => {
      view = node;
    },
    settle: (): void => view?.command("show", untracked(read)),
  };
}

/** 读屏上下轻扫调整数值。 */
const ADJUST = [{ name: "increment" }, { name: "decrement" }];

// ── 开关 ──

interface SwitchViewProps {
  checked: boolean;
  enabled: boolean;
  tint: string;
}

const SwitchView = nativeComponent<SwitchViewProps, { change: { checked: boolean } }>("fluxdown.switch", {
  props: ["checked", "enabled", "tint"],
  events: ["change"],
});

/** 只是开关本身；名称、状态与读屏由外面的开关行给出。 */
export function SystemSwitch(props: { checked: boolean; disabled?: boolean; onChange: (checked: boolean) => void }): JSX.Element {
  const owner = createOwner<SwitchViewProps>(() => ({ checked: props.checked }));
  return (
    <SwitchView
      ref={owner.ref}
      class="min-h-7 min-w-15"
      checked={props.checked}
      enabled={!props.disabled}
      tint={token("primary")}
      onChange={({ checked }) => {
        props.onChange(checked);
        owner.settle();
      }}
      testID="system-switch"
    />
  );
}

// ── 分段 ──

interface SegmentedViewProps {
  titles: readonly string[];
  selected: number;
  enabled: boolean;
  fontSize: number;
}

const SegmentedView = nativeComponent<SegmentedViewProps, { change: { selected: number }; measure: { width: number } }>(
  "fluxdown.segmented",
  { props: ["titles", "selected", "enabled", "fontSize"], events: ["change", "measure"] },
);

/** 系统控件缺省的字号；它自己不随系统字号变。 */
const SEGMENT_FONT = 13;

interface SystemSegmentedProps<K extends string> extends SegmentedProps<K> {
  /** 钉在页面的滚动内容上面：控件半透明，要垫一层页面底色，不然滚过的文字会透出来。 */
  pinned?: boolean;
  children: JSX.Element;
}

/** 系统分段控件只有一排，文字放不下就截断；字号调大或放不下时换成 `children`。 */
export function SystemSegmented<K extends string>(props: SystemSegmentedProps<K>): JSX.Element {
  const width = signal(Number.POSITIVE_INFINITY);
  /** 每一段都写全要多宽。 */
  const needed = signal(0);
  const stacked = () => isLargeText() || needed() > width();
  const selected = () => props.options.findIndex(({ key }) => key === props.selected);
  const owner = createOwner<SegmentedViewProps>(() => ({ selected: selected() }));
  return (
    <View onLayout={({ bounds }) => width.set(bounds.size.width)}>
      {/* 控件高 32，在 48 高的触控区里居中。 */}
      <If when={props.pinned && !stacked()}>
        <View class="absolute inset-x-0 bottom-2 top-2 rounded-full bg-background" style={{ pointerEvents: "none" }} />
      </If>
      <SegmentedView
        ref={owner.ref}
        class={stacked() ? "hidden" : "h-12"}
        titles={props.options.map(({ label }) => label)}
        selected={selected()}
        enabled={!props.disabled}
        fontSize={SEGMENT_FONT * fontScale()}
        onChange={(event) => {
          const option = props.options[event.selected];
          if (option !== undefined) props.onSelect(option.key);
          owner.settle();
        }}
        onMeasure={(event) => needed.set(event.width)}
        role="radiogroup"
        accessibilityLabel={props.accessibilityLabel}
      />
      <If when={stacked()}>{props.children}</If>
    </View>
  );
}

// ── 滑杆 ──

interface SliderViewProps {
  /** 0 到 1。 */
  position: number;
  enabled: boolean;
  tint: string;
}

const SliderView = nativeComponent<SliderViewProps, { change: { position: number }; end: { position: number } }>("fluxdown.slider", {
  props: ["position", "enabled", "tint"],
  events: ["change", "end"],
});

export function SystemSlider(props: SliderProps): JSX.Element {
  const range = (): SliderRange => ({ min: props.min ?? 0, max: props.max ?? 100, step: props.step ?? 1, scale: props.scale ?? "linear" });
  const position = () => positionOf(range(), props.value);
  const owner = createOwner<SliderViewProps>(() => ({ position: position() }));
  let moved = false;
  const move = (value: number) => {
    if (value === props.value) return;
    moved = true;
    props.onChange(value);
  };
  const finish = (value: number) => {
    move(value);
    if (moved) props.onChangeEnd?.(value);
    moved = false;
    owner.settle();
  };
  return (
    <SliderView
      ref={owner.ref}
      class="h-12 self-stretch"
      position={position()}
      enabled={!props.disabled}
      tint={token("primary")}
      onChange={(event) => move(valueAt(range(), event.position))}
      onEnd={(event) => finish(valueAt(range(), event.position))}
      accessible
      role="adjustable"
      accessibilityLabel={props.accessibilityLabel}
      accessibilityValue={{ text: String(props.value) }}
      accessibilityState={{ disabled: props.disabled }}
      accessibilityActions={props.disabled ? undefined : ADJUST}
      onAccessibilityAction={({ actionName }) => finish(pageBy(range(), props.value, actionName === "increment" ? 1 : -1))}
      testID={props.testID}
    />
  );
}

// ── 步进 ──

interface StepperViewProps {
  value: number;
  /** 没有上限时 `max` 为 `null`。 */
  range: { min: number; max: number | null; step: number };
  enabled: boolean;
}

const StepperView = nativeComponent<StepperViewProps, { change: { value: number }; end: { value: number } }>("fluxdown.stepper", {
  props: ["value", "range", "enabled"],
  events: ["change", "end"],
});

/** 文字在左，步进器在右。按住会连续增减，松手才算改完，中间的值只显示。 */
export function SystemStepper(props: StepperProps): JSX.Element {
  const held = signal<number | null>(null);
  const range = () => ({ min: props.min ?? 0, max: props.max ?? Number.POSITIVE_INFINITY, step: props.step ?? 1 });
  const shown = () => held() ?? props.value;
  const text = () => (props.format ? props.format(shown()) : String(shown()));
  const owner = createOwner<StepperViewProps>(() => ({ value: props.value }));
  const commit = (value: number) => {
    held.set(null);
    if (value !== props.value) props.onChange(value);
    owner.settle();
  };
  return (
    <View
      class="shrink-0 flex-row items-center gap-3"
      accessible
      role="spinbutton"
      accessibilityLabel={props.accessibilityLabel}
      accessibilityValue={{ text: text() }}
      accessibilityState={{ disabled: props.disabled }}
      accessibilityActions={props.disabled ? undefined : ADJUST}
      onAccessibilityAction={({ actionName }) => commit(stepBy(range(), props.value, actionName === "increment" ? 1 : -1))}
    >
      <Text numeric lines={1} tone={props.disabled ? "muted" : "default"}>
        {text()}
      </Text>
      <StepperView
        ref={owner.ref}
        class="h-12 min-w-20"
        value={props.value}
        range={{ ...range(), max: props.max ?? null }}
        enabled={!props.disabled}
        onChange={(event) => held.set(event.value)}
        onEnd={(event) => commit(event.value)}
        testID="system-stepper"
      />
    </View>
  );
}

// ── 时刻 ──

interface TimeViewProps {
  /** 当日第几分钟。 */
  minutes: number;
  tint: string;
}

const TimeView = nativeComponent<TimeViewProps, { change: { minutes: number } }>("fluxdown.time", {
  props: ["minutes", "tint"],
  events: ["change"],
});

export interface SystemTimeProps {
  minutes: number;
  onChange: (minutes: number) => void;
  accessibilityLabel: string;
  testID?: string;
}

export function SystemTime(props: SystemTimeProps): JSX.Element {
  const owner = createOwner<TimeViewProps>(() => ({ minutes: props.minutes }));
  return (
    <TimeView
      ref={owner.ref}
      class="h-12 min-w-16"
      minutes={props.minutes}
      tint={token("primary")}
      onChange={({ minutes }) => {
        props.onChange(minutes);
        owner.settle();
      }}
      role="group"
      accessibilityLabel={props.accessibilityLabel}
      testID={props.testID}
    />
  );
}
