// 并排的两三个数值：数字在上，名称在下，之间用竖线分开。大字号或名称放不下时一行一个，名称在左。
import type { JSX } from "nsh";
import { computed, fontScale, signal, Text as BaseText, View } from "nsh";
import { isLargeText } from "./env";
import { hairline } from "./marks";
import { Text } from "./Text";

export interface Stat {
  key: string;
  label: string;
  /** 已格式化的值，如「8.2 MB/s」「1 小时 5 分钟」；数字用大字，单位小一号。 */
  value: string;
}

/** 竖线与名称之间的留白。 */
const INSET = 16;
/** 名称里一个字母约有多宽（点）。 */
const LETTER = 7;
/** 中日韩与泰文可以在字间换行，只有拼音文字的长词会从中间断开。 */
const WORD = /[\p{Script=Latin}\p{Script=Cyrillic}]+/gu;

const longestWord = (label: string): number => Math.max(0, ...[...label.matchAll(WORD)].map(([word]) => word.length));

export function Stats(props: { items: readonly Stat[] }): JSX.Element {
  const width = signal(0);
  const stacked = computed(() => {
    if (isLargeText()) return true;
    if (width() === 0) return false;
    const room = width() / props.items.length - INSET;
    return props.items.some(({ label }) => longestWord(label) * LETTER * fontScale() > room);
  });
  return (
    <View class={stacked() ? "gap-2 self-stretch" : "flex-row self-stretch"} onLayout={({ bounds }) => width.set(bounds.size.width)}>
      <Each of={props.items} key={(item) => item.key}>
        {(item, index) => (
          <View
            class={stacked() ? "flex-row flex-wrap items-baseline justify-between gap-x-3" : `min-w-0 flex-1 flex-col-reverse justify-end gap-0.5 ${index() > 0 ? "ps-4" : ""}`}
            accessible
            accessibilityLabel={`${item().label} ${item().value}`}
          >
            <Text variant="meta" tone="muted" class="max-w-full">
              {item().label}
            </Text>
            <View class={stacked() ? "ms-auto" : ""}>
              <Value text={item().value} />
            </View>
            <If when={index() > 0 && !stacked()}>
              <View class="absolute bottom-1 start-0 top-1 bg-border" style={{ width: hairline() }} />
            </If>
          </View>
        )}
      </Each>
    </View>
  );
}

/** 一个数字与它后面的文字；时长最多有两组。 */
const PAIRS = /([\d.,:]*)(\D*)/g;

function Value(props: { text: string }): JSX.Element {
  const pairs = computed(() => [...props.text.matchAll(PAIRS)].filter(([whole]) => whole !== ""));
  const number = (index: number) => pairs()[index]?.[1] ?? "";
  const unit = (index: number) => pairs()[index]?.[2] ?? "";
  return (
    <Text variant="heading" numeric lines={1} fit={0.6}>
      {number(0)}
      <BaseText class="text-meta font-medium text-muted-foreground">{unit(0)}</BaseText>
      {number(1)}
      <BaseText class="text-meta font-medium text-muted-foreground">{unit(1)}</BaseText>
    </Text>
  );
}
