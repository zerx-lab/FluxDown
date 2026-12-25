// 搜索结果的一行：命中的文字加粗并换成强调色。
import type { JSX } from "nsh";
import { Text as Span, View } from "nsh";
import { Icon, type IconName, PAGE_COLUMN, PAGE_MARGIN, type RowMargin, Text } from "../../ui";
import { splitHits } from "./model";

export interface ResultRowProps {
  title: string;
  query: string;
  icon?: IconName;
  /** 代替 `icon`。 */
  leading?: JSX.Element;
  detail?: string;
  /** 命中在第二行时给出，第二行也高亮。 */
  detailHit?: boolean;
  /** 现在不能用的原因。 */
  reason?: string | null;
  /** 不能按下。 */
  disabled?: boolean;
  /** 尾部控件，自己接受点按。 */
  trailing?: JSX.Element;
  /** 默认 `page`；排在面板里时给 `container`。 */
  margin?: RowMargin;
  onPress: () => void;
  testID?: string;
}

export function ResultRow(props: ResultRowProps): JSX.Element {
  const blocked = () => props.disabled === true;
  return (
    <View class={`flex-row items-center ${PAGE_COLUMN} ${props.margin === "container" ? "px-4" : PAGE_MARGIN}`}>
      <View
        class="min-h-14 min-w-0 flex-1 flex-row items-center gap-3 rounded-control py-2 transition-colors duration-120 ease-out active:bg-muted"
        accessible
        role="button"
        accessibilityLabel={[props.title, props.detail, props.reason].filter(Boolean).join(", ")}
        accessibilityState={{ disabled: blocked() }}
        focusable={!blocked()}
        onPress={blocked() ? undefined : () => props.onPress()}
        testID={props.testID}
      >
        <View class="w-8 shrink-0 items-center" accessibilityElementsHidden>
          {props.leading}
          <If when={props.icon}>{(name) => <Icon name={name()} size={20} tone="muted" />}</If>
        </View>
        <View class="min-w-0 flex-1 gap-0.5">
          <Text lines={2} tone={blocked() ? "muted" : "default"}>
            <Highlight text={props.title} query={props.query} />
          </Text>
          <If when={props.detail}>
            {(detail) => (
              <Text variant="meta" tone="muted" lines={1} numeric>
                <Highlight text={detail()} query={props.detailHit ? props.query : ""} />
              </Text>
            )}
          </If>
          <If when={props.reason}>
            {(reason) => (
              <Text variant="meta" tone="muted">
                {reason()}
              </Text>
            )}
          </If>
        </View>
      </View>
      {props.trailing}
    </View>
  );
}

function Highlight(props: { text: string; query: string }): JSX.Element {
  return (
    <Each of={splitHits(props.text, props.query)} key="index">
      {(part) => <Span class={part().hit ? "font-semibold text-primary" : ""}>{part().text}</Span>}
    </Each>
  );
}
