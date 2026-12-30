// 选项块：一眼看完的几项设置，两个一排。改过的值用强调色，默认值安静。放在页面底上，自己就是一张卡片。
import type { JSX } from "nsh";
import { View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { isLargeText } from "./env";
import { ErrorLine } from "./FieldFrame";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { Spinner } from "./marks";
import { PRESS_WIDE } from "./press";
import { Text } from "./Text";

export interface OptionTileProps {
  icon: IconName;
  title: string;
  /** 当前值，默认值也要写出来。 */
  value: string;
  /** 不是默认值。 */
  changed?: boolean;
  onPress: () => void;
  /** 只读：仍显示当前值，不能操作。 */
  readOnly?: boolean;
  /** 片刻之后就能按（如当前值还没取到）：先不响应，外观不变。 */
  disabled?: boolean;
  busy?: boolean;
  error?: string | null;
  accessibilityHint?: string;
  testID?: string;
}

/** 选项块的容器；宽的栏里四个一排。 */
export function OptionGrid(props: { children?: JSX.Element }): JSX.Element {
  return <View class="flex-row flex-wrap gap-3 self-stretch">{props.children}</View>;
}

export function OptionTile(props: OptionTileProps): JSX.Element {
  return (
    <BaseButton
      onPress={() => props.onPress()}
      disabled={props.readOnly === true || props.disabled === true || props.busy === true}
      busy={props.busy}
      accessibilityLabel={props.title}
      accessibilityDescription={[props.value, props.error].filter(Boolean).join(", ")}
      accessibilityHint={props.accessibilityHint}
      testID={props.testID}
      class={`min-w-0 grow gap-1 rounded-container bg-card px-4 py-3 active:bg-muted ${PRESS_WIDE} ${isLargeText() ? "basis-full" : "basis-[40%] @[600px]:basis-[20%]"}`}
    >
      <View class="flex-row items-center gap-2">
        <If when={props.busy} else={<Icon name={props.icon} size={16} tone={props.changed && !props.readOnly ? "primary" : "muted"} />}>
          <Spinner size={16} tone="muted" accessibilityLabel={null} />
        </If>
        <Text variant="meta" tone="muted" lines={isLargeText() ? 2 : 1} class="min-w-0 shrink">
          {props.title}
        </Text>
      </View>
      {/* 只有一个词时换行会从词中间断开，改为缩小到一行。 */}
      <Text
        weight="medium"
        tone={props.readOnly ? "muted" : props.changed ? "primary" : "default"}
        lines={props.value.includes(" ") ? 2 : 1}
        fit={props.value.includes(" ") ? undefined : 0.75}
        numeric
      >
        {props.value}
      </Text>
      <If when={props.error}>{(error) => <ErrorLine text={error()} />}</If>
    </BaseButton>
  );
}
