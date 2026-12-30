// 内容容器：分组、卡片、横幅、空状态、折叠区。分组只有一层，容器里不再放容器。
import type { JSX } from "nsh";
import { context, signal, View } from "nsh";
import { Button as BaseButton, Collapsible } from "nsh/base";
import { Button, IconButton } from "./Button";
import { isLargeText } from "./env";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { slot } from "./slot";
import { uiStrings } from "./strings";
import { Text, type TextTone } from "./Text";
import type { ButtonAction } from "./types";

export interface CardProps {
  /** 内边距；放 `Row` 时用 `none`（默认）。 */
  padding?: "none" | "md";
  /** 整张卡片可按时给出，此时必须有 `accessibilityLabel`。 */
  onPress?: () => void;
  accessibilityLabel?: string;
  testID?: string;
  children?: JSX.Element;
}

/**
 * 面板自带左右边距时为 true。面板本身就是一层容器：里面的分组不再画卡片，行铺满左右两边，
 * 行里的文字与上下的输入框、标题对齐。
 */
export const InSheet = context(false);

export function Card(props: CardProps): JSX.Element {
  const inSheet = InSheet();
  // 裁掉第一行上沿的分隔线。
  const card = inSheet ? "-mx-4 overflow-hidden" : "self-stretch overflow-hidden rounded-container bg-card";
  const layout = () => `${card} ${props.padding === "md" ? "gap-3 p-4" : ""}`;
  return (
    <If
      when={props.onPress !== undefined}
      else={
        <View class={layout()} testID={props.testID}>
          {props.children}
        </View>
      }
    >
      <BaseButton
        onPress={() => props.onPress?.()}
        accessibilityLabel={props.accessibilityLabel}
        testID={props.testID}
        class={`${layout()} transition-colors duration-120 ease-out active:bg-muted`}
      >
        {props.children}
      </BaseButton>
    </If>
  );
}

export interface SectionProps {
  title?: string;
  /** 标题下的说明：这一组影响谁、有什么后果。 */
  description?: string;
  /** 标题右侧的动作，用 `Button` 的 `ghost` + `sm`。 */
  action?: JSX.Element;
  /** 容器下方的补充说明。 */
  footer?: string;
  /** 不画容器，内容自带 `Card` 或是标签条。 */
  plain?: boolean;
  testID?: string;
  children?: JSX.Element;
}

export function Section(props: SectionProps): JSX.Element {
  const action = slot(() => props.action);
  const inset = InSheet() ? "" : "px-1";
  return (
    <View class="gap-2 self-stretch" testID={props.testID}>
      <If when={props.title !== undefined || props.description !== undefined || action.filled()}>
        <View class={`flex-row flex-wrap items-center gap-x-3 ${inset}`}>
          <View class={`min-w-0 shrink grow gap-0.5 ${isLargeText() ? "basis-full" : "basis-40"}`}>
            <If when={props.title}>
              {(title) => (
                <Text variant="meta" weight="strong" header>
                  {title()}
                </Text>
              )}
            </If>
            <If when={props.description}>
              {(description) => (
                <Text variant="meta" tone="muted">
                  {description()}
                </Text>
              )}
            </If>
          </View>
          <If when={action.filled()}>
            {/* 按钮比标题高，抵掉多出的部分：动作出现时下面的内容不往下跳。 */}
            <View class={`max-w-full ${isLargeText() ? "-ml-3" : "-my-2"}`}>{action.view()}</View>
          </If>
        </View>
      </If>
      <If when={!props.plain} else={<View class="gap-3 self-stretch">{props.children}</View>}>
        <Card>{props.children}</Card>
      </If>
      <If when={props.footer}>
        {(footer) => (
          <View class={inset}>
            <Text variant="meta" tone="muted">
              {footer()}
            </Text>
          </View>
        )}
      </If>
    </View>
  );
}

export type BannerTone = "info" | "success" | "warning" | "error";

export interface BannerProps {
  tone: BannerTone;
  title: string;
  /** 为什么、现在能做什么。 */
  message?: string;
  actions?: readonly ButtonAction[];
  /** 原始错误，收在「详情」里，可选中复制。 */
  detail?: string;
  /** 给出后右上角可关闭。 */
  onClose?: () => void;
}

const BANNERS: Record<BannerTone, { background: string; icon: IconName; tone: TextTone }> = {
  info: { background: "bg-primary-soft", icon: "info", tone: "primary" },
  success: { background: "bg-success-soft", icon: "circle-check", tone: "success" },
  warning: { background: "bg-warning-soft", icon: "triangle-alert", tone: "warning" },
  error: { background: "bg-destructive-soft", icon: "circle-alert", tone: "destructive" },
};

/** 横幅：影响整页的问题，说明原因并给出动作。 */
export function Banner(props: BannerProps): JSX.Element {
  const look = () => BANNERS[props.tone];
  const expanded = signal(false);
  const actions = (): readonly ButtonAction[] => {
    const given = props.actions ?? [];
    if (!props.detail) return given;
    const toggle = () => expanded.update((open) => !open);
    return [...given, { label: uiStrings().details, icon: expanded() ? "chevron-up" : "chevron-down", onPress: toggle }];
  };
  return (
    <View class={`gap-1 self-stretch rounded-container p-4 ${look().background}`} accessibilityLiveRegion="polite">
      <View class="flex-row gap-3">
        <Icon name={look().icon} size={24} tone={look().tone} />
        <View class="min-w-0 flex-1 gap-1">
          <Text weight="strong">{props.title}</Text>
          <If when={props.message}>{(message) => <Text variant="meta">{message()}</Text>}</If>
        </View>
        <If when={props.onClose}>
          <View class="-my-3 -mr-3">
            <IconButton icon="x" tone="muted" label={uiStrings().close} onPress={() => props.onClose?.()} />
          </View>
        </If>
      </View>
      {/* 动作文字与标题对齐；大字号时用满整个宽度。 */}
      <If when={actions().length > 0}>
        <View class={`flex-row flex-wrap gap-1 ${isLargeText() ? "-ml-3" : "ml-6"}`}>
          <Each of={actions()} key="index">
            {(action) => (
              <Button
                variant="ghost"
                size="sm"
                label={action().label}
                icon={action().icon}
                busy={action().busy}
                disabled={action().disabled}
                onPress={() => action().onPress()}
              />
            )}
          </Each>
        </View>
      </If>
      <If when={expanded() && props.detail}>
        {(detail) => (
          <View class={isLargeText() ? "" : "ml-9"}>
            <Text variant="meta" tone="muted" selectable>
              {detail()}
            </Text>
          </View>
        )}
      </If>
    </View>
  );
}

export interface EmptyStateProps {
  icon?: IconName;
  title: string;
  message?: string;
  /** 第一个是主按钮；最多两个。 */
  actions?: readonly ButtonAction[];
}

export function EmptyState(props: EmptyStateProps): JSX.Element {
  return (
    <View class="items-center gap-4 self-stretch px-4 py-12">
      <If when={props.icon}>{(name) => <Icon name={name()} size={32} tone="muted" />}</If>
      <View class="w-full max-w-90 items-center gap-1.5">
        <Text variant="heading" align="center" class="max-w-full">
          {props.title}
        </Text>
        <If when={props.message}>
          {(message) => (
            <Text tone="muted" align="center" class="max-w-full">
              {message()}
            </Text>
          )}
        </If>
      </View>
      <If when={props.actions && props.actions.length > 0}>
        <View class="flex-row flex-wrap justify-center gap-3 self-stretch">
          <Each of={props.actions} key="index">
            {(action, index) => (
              <Button
                variant={index() === 0 ? "primary" : "secondary"}
                label={action().label}
                icon={action().icon}
                busy={action().busy}
                disabled={action().disabled}
                onPress={() => action().onPress()}
              />
            )}
          </Each>
        </View>
      </If>
    </View>
  );
}

export interface DisclosureProps {
  title: string;
  /** 收起时也要看到的概况，如「已改 2 项」。 */
  summary?: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  testID?: string;
  children?: JSX.Element;
}

/** 折叠区：内容收起后仍保留输入与滚动位置。 */
export function Disclosure(props: DisclosureProps): JSX.Element {
  return (
    <Collapsible class="self-stretch" open={props.open} reveal content={<View class="gap-4 pb-1 pt-2">{props.children}</View>}>
      <BaseButton
        onPress={() => props.onOpenChange(!props.open)}
        expanded={props.open}
        accessibilityLabel={props.title}
        accessibilityDescription={props.summary}
        testID={props.testID}
        class="min-h-12 flex-row items-center gap-3 rounded-control transition-colors duration-120 ease-out active:bg-muted"
      >
        <View class="min-w-0 flex-1 flex-row flex-wrap items-baseline gap-x-2">
          <Text weight="medium" class="max-w-full shrink">
            {props.title}
          </Text>
          <If when={props.summary}>
            {(summary) => (
              <Text variant="meta" tone="muted" class="max-w-full shrink">
                {summary()}
              </Text>
            )}
          </If>
        </View>
        <View class={`transition-transform duration-200 ease-out motion-reduce:transition-none ${props.open ? "rotate-180" : ""}`}>
          <Icon name="chevron-down" size={20} tone="muted" />
        </View>
      </BaseButton>
    </Collapsible>
  );
}
