// 分段选择：2 到 4 个并列选项，底块在选项间滑动，也可以按住拖过去，松手才选中。
// 大字号时改为竖排，只能点按；iOS 用系统分段控件，放不下时同样改为竖排。
import type { JSX, ViewRef } from "nsh";
import { View } from "nsh";
import { Radio, RadioGroup } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { isLargeText } from "./env";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { hasSystemControl, SystemSegmented } from "./ios/controls";
import { createLens } from "./lens";
import { Text } from "./Text";

/** 拖动时底块放大多少。 */
const THUMB_GROWTH = 0.06;
const THUMB = "absolute left-0 top-0 rounded-inset bg-card shadow-sm dark:bg-muted-foreground/25";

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
  const lens = createLens({
    keys: () => props.options.map(({ key }) => key),
    selected: () => props.selected,
    onSelect: (key) => {
      const option = props.options.find((candidate) => candidate.key === key);
      if (option !== undefined && option.key !== props.selected) props.onSelect(option.key);
    },
    hops: false,
  });
  // 只要有一个拖动监听，外层就滚不动；不能拖时全部撤掉。
  const draggable = () => !props.stacked && !props.disabled;
  const lit = (key: K) => (draggable() ? lens.over() : props.selected) === key;
  // 选项等宽（竖排时等高）：量好之前与竖排时，底块按自身尺寸的倍数平移。
  const share = (): `${number}%` => `${100 / props.options.length}%`;
  const shift = (): `${number}%` => `${Math.max(0, index()) * 100}%`;
  let bar: ViewRef | undefined;
  /** 页面会滚动、推入，每次按下重新量容器在屏幕上的位置。 */
  const locate = async () => {
    const box = await bar?.measure();
    if (box) lens.placeBar(box.pagePosition.x);
  };
  return (
    <RadioGroup accessibilityLabel={props.accessibilityLabel} class="rounded-control bg-muted p-1">
      <View
        ref={(node: ViewRef) => {
          bar = node;
        }}
        class={props.stacked ? "flex-col" : "flex-row"}
        panActivation={draggable() ? { activeOffsetX: 6, failOffsetY: 10 } : undefined}
        pan={draggable() ? { x: lens.finger } : undefined}
        onTouchStart={() => void locate()}
        onPanStart={draggable() ? lens.startDrag : undefined}
        onResponderMove={draggable() ? lens.drag : undefined}
        onPanEnd={draggable() ? lens.endDrag : undefined}
      >
        <If
          when={!props.stacked && lens.placed()}
          else={
            <View
              class={THUMB}
              style={{
                width: props.stacked ? "100%" : share(),
                height: props.stacked ? share() : "100%",
                translate: props.stacked ? [0, shift()] : [shift(), 0],
                opacity: index() < 0 ? 0 : 1,
              }}
            />
          }
        >
          <View
            class={`${THUMB} bottom-0`}
            style={{
              width: lens.width(),
              translate: [lens.center.sub(lens.width() / 2), 0],
              scale: lens.raised.mul(THUMB_GROWTH).add(1),
              opacity: index() < 0 ? 0 : 1,
            }}
          />
        </If>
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
              onLayout={({ bounds }) =>
                lens.placeItem(option().key, { center: bounds.origin.x + bounds.size.width / 2, width: bounds.size.width })
              }
              class={`min-h-10 flex-row items-center justify-center gap-1.5 px-1 transition-colors duration-120 ease-out active:text-foreground disabled:opacity-40 ${lit(option().key) ? "text-foreground" : "text-muted-foreground"} ${props.stacked ? "" : "flex-1 basis-0"}`}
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
