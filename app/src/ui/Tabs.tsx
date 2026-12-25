// 页内分段：切换同一个对象的几部分内容，放在 `Page` 的 `pinned` 里。
// 放得下时是分段控件（iOS 用系统的），放不下或字号调大时换成一排可以横向滚动的标签。
import type { JSX } from "nsh";
import { Scroll, View } from "nsh";
import { Chip } from "./Chip";
import { isLargeText } from "./env";
import { hasSystemControl, SystemSegmented } from "./ios/controls";
import { Choices, type SegmentedProps } from "./Segmented";

/** 自绘的分段控件最多几段；系统的自己量得出放不放得下。 */
const MAX_DRAWN = 4;

export function Tabs<K extends string>(props: SegmentedProps<K>): JSX.Element {
  if (hasSystemControl("segmented")) {
    return (
      <SystemSegmented {...props} pinned>
        <Strip {...props} />
      </SystemSegmented>
    );
  }
  return (
    <If when={props.options.length > MAX_DRAWN || isLargeText()} else={<Choices {...props} stacked={false} />}>
      <Strip {...props} />
    </If>
  );
}

/** 滚动时一直到页面边缘。 */
function Strip<K extends string>(props: SegmentedProps<K>): JSX.Element {
  return (
    <View class="-mx-4">
      <Scroll horizontal scrollbar={false}>
        <View class="flex-row gap-2 px-4">
          <Each of={props.options} key={(option) => option.key}>
            {(option) => (
              <Chip
                label={option().label}
                selected={option().key === props.selected}
                onPress={() => props.onSelect(option().key)}
                testID={props.testID && `${props.testID}-${option().key}`}
              />
            )}
          </Each>
        </View>
      </Scroll>
    </View>
  );
}
