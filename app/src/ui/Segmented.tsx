// 分段选择：2 到 4 个并列选项，底块在选项间滑动。大字号时改为竖排；iOS 用系统分段控件，放不下时同样改为竖排。
import type { JSX } from "nsh";
import { View } from "nsh";
import { Radio, RadioGroup } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { isLargeText } from "./env";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { hasSystemControl, SystemSegmented } from "./ios/controls";
import { Text } from "./Text";

export interface SegmentedOption<K extends string> {
  key: K;
  label: string;
  /** 文字旁的装饰；系统分段控件只写文字，不画它。 */
  icon?: IconName;
}

export interface SegmentedProps<K extends string> {
  options: readonly SegmentedOption<K>[];
  selected: K;
  onSelect: (key: K) => void;
  /** 读屏名称：这一组在选什么。 */
  accessibilityLabel: string;
  disabled?: boolean;
  /** 每一项是 `<testID>-<key>`；系统分段控件没有。 */
  testID?: string;
}

export function Segmented<K extends string>(props: SegmentedProps<K>): JSX.Element {
  if (!hasSystemControl("segmented")) return <Choices {...props} stacked={isLargeText()} />;
  return (
    <SystemSegmented {...props}>
      <Choices {...props} stacked />
    </SystemSegmented>
  );
}

export function Choices<K extends string>(props: SegmentedProps<K> & { stacked: boolean }): JSX.Element {
  const index = () => props.options.findIndex((option) => option.key === props.selected);
  // 选项等宽（竖排时等高），底块按自身尺寸的倍数平移，不需要测量。
  const share = (): `${number}%` => `${100 / props.options.length}%`;
  const shift = (): `${number}%` => `${Math.max(0, index()) * 100}%`;
  return (
    <RadioGroup accessibilityLabel={props.accessibilityLabel} class="rounded-control bg-muted p-1">
      <View class={props.stacked ? "flex-col" : "flex-row"}>
        {/* 平移总是向右；从右到左时整层镜像，底块才跟着选项走。 */}
        <View class="absolute inset-0 rtl:-scale-x-100">
          <View
            class="absolute left-0 top-0 rounded-inset bg-card shadow-sm transition-transform duration-200 ease-out motion-reduce:transition-none dark:bg-muted-foreground/25"
            style={{
              width: props.stacked ? "100%" : share(),
              height: props.stacked ? share() : "100%",
              translate: props.stacked ? [0, shift()] : [shift(), 0],
              opacity: index() < 0 ? 0 : 1,
            }}
          />
        </View>
        <Each of={props.options} key={(option) => option.key}>
          {(option) => (
            <Radio
              checked={option().key === props.selected}
              disabled={props.disabled}
              onChange={() => {
                Haptics.selection();
                props.onSelect(option().key);
              }}
              hitSlop={{ top: 4, bottom: 4 }}
              accessibilityLabel={option().label}
              testID={props.testID && `${props.testID}-${option().key}`}
              class={`min-h-10 flex-row items-center justify-center gap-1.5 px-1 text-muted-foreground checked:text-foreground disabled:opacity-40 ${props.stacked ? "" : "flex-1 basis-0"}`}
            >
              <If when={option().icon}>{(name) => <Icon name={name()} size={16} />}</If>
              <Text variant="meta" weight="medium" tone="inherit" lines={1} fit={0.8} class="shrink">
                {option().label}
              </Text>
            </Radio>
          )}
        </Each>
      </View>
    </RadioGroup>
  );
}
