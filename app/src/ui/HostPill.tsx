// 主机标签：状态点、主机名、下拉箭头；点开主机切换。
import type { JSX } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { Icon } from "./Icon";
import { StatusDot } from "./marks";
import { PRESS } from "./press";
import { Text } from "./Text";
import type { StatusTone } from "./types";

export interface HostPillProps {
  name: string;
  status: StatusTone;
  /** 状态文字，如「正在重连」「密钥已失效」；正常时不写。 */
  detail?: string;
  onPress: () => void;
  accessibilityHint?: string;
}

function backgroundOf(status: StatusTone): string {
  if (status === "error") return "bg-destructive-soft";
  if (status === "warning") return "bg-warning-soft";
  return "bg-muted";
}

export function HostPill(props: HostPillProps): JSX.Element {
  return (
    <BaseButton
      onPress={() => props.onPress()}
      hasPopup
      hitSlop={{ top: 6, bottom: 6 }}
      accessibilityLabel={props.name}
      accessibilityDescription={props.detail}
      accessibilityHint={props.accessibilityHint}
      class={`min-h-9 max-w-full shrink flex-row items-center gap-2 self-start rounded-full py-1.5 pl-3 pr-2.5 ${PRESS} active:bg-border ${backgroundOf(props.status)}`}
    >
      <StatusDot status={props.status} />
      <Text variant="meta" weight="medium" lines={1} class="shrink">
        {props.name}
      </Text>
      <If when={props.detail}>
        {(detail) => (
          <Text variant="meta" tone="muted" lines={1} class="shrink">
            {detail()}
          </Text>
        )}
      </If>
      <Icon name="chevron-down" size={16} tone="muted" />
    </BaseButton>
  );
}
