// 开关与复选框。
import type { JSX } from "nsh";
import { createAnimatedValue, effect, signal, untracked, View } from "nsh";
import { Checkbox as BaseCheckbox, Switch as BaseSwitch } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { settle } from "../theme/motion";
import { Icon } from "./Icon";
import { hasSystemControl, SystemSwitch } from "./ios/controls";
import { CHECK_POP } from "./press";
import { Text } from "./Text";

/** 自绘开关的滑块从关到开走多远：轨道 52，滑块 24，两侧各留 4。 */
const TRAVEL = 20;
/** 甩得比这快（点 / 秒）就按方向决定，不看过没过半。 */
const FLICK = 300;

export interface SwitchProps {
  checked: boolean;
  /** 返回时 `checked` 就该是新值：要等主机答复的先显示新值，失败再恢复。没有变的话，系统开关会当作不采纳而回到原处。 */
  onChange: (checked: boolean) => void;
  /** 读屏名称。 */
  accessibilityLabel: string;
  disabled?: boolean;
  testID?: string;
}

/** 单独的开关；设置行请用 `Row` 的 `toggle`，整行都能按。 */
export function Switch(props: SwitchProps): JSX.Element {
  return <SwitchArea {...props} class="h-12 shrink-0 justify-center" />;
}

export interface SwitchAreaProps extends SwitchProps {
  accessibilityDescription?: string;
  accessibilityHint?: string;
  class: string;
  /** 开关旁边的内容；读屏不逐个读，要读的写进名称与说明。 */
  children?: JSX.Element;
}

/** 一块按下就切换的区域，里面有一个开关：`Switch` 与整行就是开关的 `Row` 共用。读屏只读一次。 */
export function SwitchArea(props: SwitchAreaProps): JSX.Element {
  const Control = hasSystemControl("switch") ? SystemSwitch : DrawnSwitch;
  return (
    <BaseSwitch
      checked={props.checked}
      onChange={({ checked }) => {
        Haptics.selection();
        props.onChange(checked);
      }}
      disabled={props.disabled}
      accessibilityLabel={props.accessibilityLabel}
      accessibilityDescription={props.accessibilityDescription}
      accessibilityHint={props.accessibilityHint}
      testID={props.testID}
      class={props.class}
      trackClass="shrink-0"
      thumbClass="group/switch"
      thumb={<Control checked={props.checked} disabled={props.disabled} onChange={props.onChange} />}
    >
      {props.children}
    </BaseSwitch>
  );
}

/**
 * 开关本身：滑块跟着手指走，过半或甩出去就切换；按住时滑块变大。
 * 能拖的视图在 Android 上会吞掉落在它上面的轻点，外面的开关行收不到，所以这里也接一份；读屏与键盘只用外面那一项。
 */
function DrawnSwitch(props: { checked: boolean; disabled?: boolean; onChange: (checked: boolean) => void }): JSX.Element {
  const target = () => (props.checked ? TRAVEL : 0);
  /** 拖动时由系统直接写，可能超出两端。 */
  const finger = createAnimatedValue(untracked(target));
  const held = signal(false);
  const along = (from: number, to: number) => finger.interpolate({ inputRange: [0, TRAVEL], outputRange: [from, to] });
  effect(() => {
    const to = target();
    if (!untracked(held)) void settle(finger, to);
  });
  const enabled = () => !props.disabled;
  const change = (checked: boolean) => {
    Haptics.selection();
    props.onChange(checked);
  };
  return (
    <View
      class={`group/knob h-12 w-13 justify-center ${props.disabled ? "opacity-40" : ""}`}
      testID="drawn-switch"
      accessibilityElementsHidden
      focusable={false}
      onPress={enabled() ? () => change(!props.checked) : undefined}
      // 只要有一个拖动监听，外层就滚不动；停用时全部撤掉。
      panActivation={enabled() ? { activeOffsetX: 4, failOffsetY: 10 } : undefined}
      pan={enabled() ? { x: finger } : undefined}
      onPanStart={enabled() ? () => held.set(true) : undefined}
      onPanEnd={
        enabled()
          ? ({ cancelled, translation, velocity }) => {
              held.set(false);
              const was = untracked(() => props.checked);
              const at = (was ? TRAVEL : 0) + translation.x;
              const next = Math.abs(velocity.x) > FLICK ? velocity.x > 0 : at > TRAVEL / 2;
              if (!cancelled && next !== was) change(next);
              // 没有采纳时回到原处。
              void settle(finger, untracked(target), velocity.x);
            }
          : undefined
      }
    >
      <View class="h-8 self-stretch rounded-full bg-muted-foreground/75" />
      <View class="absolute inset-x-0 top-2 h-8 rounded-full bg-primary" style={{ opacity: along(0, 1) }} />
      <View class="absolute left-1 top-3" style={{ translate: [along(0, TRAVEL), 0] }}>
        <View
          class={`size-6 rounded-full bg-card shadow-sm transition-transform duration-120 ease-out group-active/switch:scale-[1.15] group-active/knob:scale-[1.15] motion-reduce:scale-100 ${held() ? "scale-[1.15]" : ""}`}
        >
          <View class="absolute inset-0 rounded-full bg-primary-foreground" style={{ opacity: along(0, 1) }} />
        </View>
      </View>
    </View>
  );
}

export interface CheckboxProps {
  /** `"mixed"`：只选中了一部分。 */
  checked: boolean | "mixed";
  onChange: (checked: boolean) => void;
  /** 右侧文字，同时是读屏名称。 */
  label?: string;
  /** 没有 `label` 时必须给出。 */
  accessibilityLabel?: string;
  disabled?: boolean;
  testID?: string;
}

const CHECK_BOX =
  "group size-6 shrink-0 items-center justify-center rounded-inset border-2 border-muted-foreground transition-colors duration-120 ease-out checked:border-primary checked:bg-primary indeterminate:border-primary indeterminate:bg-primary";

export function Checkbox(props: CheckboxProps): JSX.Element {
  return (
    <BaseCheckbox
      checked={props.checked === true}
      indeterminate={props.checked === "mixed"}
      onChange={({ checked }) => {
        Haptics.selection();
        props.onChange(checked);
      }}
      disabled={props.disabled}
      accessibilityLabel={props.accessibilityLabel}
      testID={props.testID}
      class={`min-h-12 min-w-12 flex-row items-center gap-3 disabled:opacity-40 ${props.label === undefined ? "justify-center" : ""}`}
      indicatorClass={CHECK_BOX}
      indicator={<CheckMark />}
    >
      <If when={props.label}>{(label) => <Text class="shrink">{label()}</Text>}</If>
    </BaseCheckbox>
  );
}

function CheckMark(): JSX.Element {
  return (
    <>
      <View class={CHECK_POP}>
        <Icon name="check" size={16} />
      </View>
      <View class="absolute h-0.5 w-3 scale-0 rounded-full bg-primary-foreground transition-transform duration-200 ease-out group-indeterminate:scale-100 motion-reduce:transition-none" />
    </>
  );
}
