// P2P 详情分段共用的小件。
import type { JSX } from "nsh";
import { View } from "nsh";
import { fmt, t } from "../../../i18n";
import { reasonOf } from "../../../shell";
import { session } from "../../../store";
import { Banner, Card, Icon, Row, Skeleton, Text } from "../../../ui";
import { copyText } from "../../group/actions";
import type { Poll } from "./poll";

/** 第一次响应之前的占位、取不到时的原因与重试。有数据后失败只加一行说明，不清空。 */
export function PollStatus<T>(props: { poll: Poll<T> }): JSX.Element {
  const failure = () => {
    const error = props.poll.error();
    return error === null ? null : reasonOf(error);
  };
  return (
    <If
      when={failure()}
      else={
        <If when={props.poll.data() === null}>
          <If
            when={!session.readonly()}
            else={
              <Text variant="meta" tone="muted">
                {t("appPeerWaitHost")}
              </Text>
            }
          >
            <Card padding="md">
              <View class="gap-4" accessibilityLabel={t("btGuardLoading")} accessible>
                <Each of={["70%", "55%", "62%"] as const} key={(width) => width}>
                  {(width) => (
                    <View class="gap-2">
                      <Skeleton width={width()} height={16} />
                      <Skeleton width="40%" height={12} />
                    </View>
                  )}
                </Each>
              </View>
            </Card>
          </If>
        </If>
      }
    >
      {(text) => (
        <Banner
          tone={props.poll.data() === null ? "error" : "warning"}
          title={props.poll.data() === null ? t("appPeerLoadFailed") : t("appPeerStale")}
          message={text()}
          actions={[{ label: t("appPeerRetry"), icon: "rotate-cw", disabled: session.readonly(), onPress: () => props.poll.refresh() }]}
        />
      )}
    </If>
  );
}

/** 右侧两行速率；没有流量时也占同样的高度，行高不随数据变化。 */
export function Rates(props: { down: number; up?: number }): JSX.Element {
  return (
    <View class="items-end gap-0.5">
      <Rate icon="arrow-down" value={props.down} />
      <If when={props.up !== undefined}>
        <Rate icon="arrow-up" value={props.up ?? 0} />
      </If>
    </View>
  );
}

function Rate(props: { icon: "arrow-down" | "arrow-up"; value: number }): JSX.Element {
  return (
    <View class="flex-row items-center gap-1">
      <Icon name={props.icon} size={14} tone="muted" />
      <Text variant="meta" tone={props.value > 0 ? "default" : "muted"} numeric>
        {props.value > 0 ? fmt.speed(props.value) : "—"}
      </Text>
    </View>
  );
}

/** 点一下复制的只读字段。 */
export function CopyRow(props: { title: string; value: string }): JSX.Element {
  return (
    <Row
      title={props.title}
      description={props.value}
      accessory="copy"
      accessibilityHint={t("webCopy")}
      onPress={() => void copyText(props.value)}
    />
  );
}
