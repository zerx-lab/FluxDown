// 标签：筛选项，或已生效的条件（带移除）。
import type { JSX } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { PRESS } from "./press";
import { Text } from "./Text";

export interface ChipProps {
  label: string;
  icon?: IconName;
  /** 数量，写在文字后面。 */
  count?: number | string;
  selected?: boolean;
  onPress?: () => void;
  /** 给出后整个标签按下即移除，尾部画叉；`removeLabel` 是读屏名称，如「移除条件：视频」。 */
  onRemove?: () => void;
  removeLabel?: string;
  disabled?: boolean;
  testID?: string;
}

export function Chip(props: ChipProps): JSX.Element {
  const press = () => {
    if (props.onRemove) {
      props.onRemove();
      return;
    }
    Haptics.selection();
    props.onPress?.();
  };
  return (
    <BaseButton
      onPress={press}
      disabled={props.disabled}
      selected={props.selected}
      hitSlop={{ top: 6, bottom: 6 }}
      accessibilityLabel={props.onRemove ? (props.removeLabel ?? props.label) : props.count === undefined ? props.label : `${props.label} ${props.count}`}
      testID={props.testID}
      class={`min-h-9 max-w-full shrink-0 flex-row items-center gap-1.5 rounded-full bg-muted px-3.5 py-1.5 text-foreground ${PRESS} active:bg-border selected:bg-primary-soft selected:text-primary disabled:opacity-40`}
    >
      <If when={props.icon}>{(name) => <Icon name={name()} size={16} />}</If>
      <Text variant="meta" weight="medium" tone="inherit" lines={1} class="min-w-0 shrink">
        {props.label}
      </Text>
      <If when={props.count !== undefined}>
        <Text variant="meta" tone={props.selected ? "inherit" : "muted"} numeric>
          {String(props.count)}
        </Text>
      </If>
      <If when={props.onRemove}>
        <Icon name="x" size={16} tone={props.selected ? "inherit" : "muted"} />
      </If>
    </BaseButton>
  );
}
