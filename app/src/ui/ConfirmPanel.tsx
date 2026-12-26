// 确认面板：一个问题，几种互斥的做法，各自写清后果。只有一种做法时用系统确认框。
import type { JSX } from "nsh";
import { View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { Spinner } from "./marks";
import { PRESS_WIDE } from "./press";
import { Sheet, type SheetProps } from "./Sheet";
import { Text } from "./Text";

export interface ConfirmAction {
  id: string;
  /** 动词开头，写出结果，如「删除任务，保留文件」。 */
  label: string;
  /** 后果，或不可用的原因。 */
  detail?: string;
  icon?: IconName;
  /** 不可恢复的做法。 */
  destructive?: boolean;
  busy?: boolean;
  disabled?: boolean;
  onPress: () => void;
}

export interface ConfirmPanelProps extends Pick<SheetProps, "open" | "onClose" | "onExited" | "title" | "testID"> {
  /** 影响的对象与所在机器。 */
  message?: string;
  actions: readonly ConfirmAction[];
  /** 做法之上的补充内容，如文件清单、「不再询问」。 */
  children?: JSX.Element;
}

/** 按下做法后由外层执行并关闭；执行中给该项 `busy`，面板随之不能划走。 */
export function ConfirmPanel(props: ConfirmPanelProps): JSX.Element {
  const working = () => props.actions.some((action) => action.busy);
  return (
    <Sheet
      open={props.open}
      onClose={props.onClose}
      onExited={props.onExited}
      title={props.title}
      description={props.message}
      dismissible={!working()}
      testID={props.testID}
    >
      {props.children}
      <View class="gap-2">
        <Each of={props.actions} key={(action) => action.id}>
          {(action) => <ActionCard action={action()} locked={working()} />}
        </Each>
      </View>
    </Sheet>
  );
}

function ActionCard(props: { action: ConfirmAction; locked: boolean }): JSX.Element {
  const ink = () => (props.action.destructive ? "text-destructive" : "text-foreground");
  const surface = () => (props.action.destructive ? "bg-destructive-soft active:bg-destructive/25" : "bg-muted active:bg-border");
  const faded = () => (props.action.disabled ? "opacity-40" : "");
  return (
    <BaseButton
      onPress={() => props.action.onPress()}
      disabled={props.action.disabled || props.locked}
      busy={props.action.busy}
      accessibilityLabel={props.action.label}
      accessibilityDescription={props.action.detail}
      class={`min-h-14 flex-row items-center gap-3 rounded-control px-4 py-3 ${PRESS_WIDE} ${ink()} ${surface()}`}
    >
      <If when={props.action.busy} else={<If when={props.action.icon}>{(name) => <Icon name={name()} size={24} class={faded()} />}</If>}>
        <Spinner size={24} accessibilityLabel={null} />
      </If>
      <View class="min-w-0 flex-1 gap-0.5">
        <Text tone="inherit" weight="medium" class={faded()}>
          {props.action.label}
        </Text>
        <If when={props.action.detail}>{(detail) => <Text variant="meta">{detail()}</Text>}</If>
      </View>
    </BaseButton>
  );
}
