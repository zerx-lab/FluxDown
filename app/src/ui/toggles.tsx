// 开关与复选框。
import type { JSX } from "nsh";
import { View } from "nsh";
import { Checkbox as BaseCheckbox, Switch as BaseSwitch } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { Icon } from "./Icon";
import { hasSystemControl, SystemSwitch } from "./ios/controls";
import { Text } from "./Text";

const SWITCH_TRACK =
  "h-8 w-13 shrink-0 rounded-full bg-muted-foreground/75 p-1 transition-colors duration-120 ease-out checked:bg-primary disabled:opacity-40";
const SWITCH_THUMB =
  "size-6 rounded-full bg-card transition duration-120 ease-out ltr:checked:translate-x-5 rtl:checked:-translate-x-5 checked:bg-primary-foreground motion-reduce:transition-none";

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
  const system = hasSystemControl("switch");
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
      trackClass={system ? "shrink-0" : SWITCH_TRACK}
      thumbClass={system ? undefined : SWITCH_THUMB}
      thumb={system ? <SystemSwitch checked={props.checked} disabled={props.disabled} onChange={props.onChange} /> : undefined}
    >
      {props.children}
    </BaseSwitch>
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
      <View class="hidden text-primary-foreground group-checked:flex">
        <Icon name="check" size={16} />
      </View>
      <View class="hidden h-0.5 w-3 rounded-full bg-primary-foreground group-indeterminate:flex" />
    </>
  );
}
