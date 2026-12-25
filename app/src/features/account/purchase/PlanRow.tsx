// 一个可选的套餐：名称、周期、卖点在左，价格在右。不能买时写明原因。
import type { JSX } from "nsh";
import { View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../../i18n";
import { campaignProgress, formatMinor, localDate, priceDisplay } from "../../../shared/billing";
import type { CloudPlan } from "../../../shared/protocol";
import { Badge, Icon, Text } from "../../../ui";
import { periodText, type PurchaseFlow } from "./flow";

export function PlanRow(props: { plan: CloudPlan; flow: PurchaseFlow }): JSX.Element {
  const state = () => props.flow.stateOf(props.plan);
  const price = () => priceDisplay(props.plan, state(), props.flow.credit());
  const able = () => state() === "available" || state() === "renewable";
  const owned = () => state() === "current" || state() === "renewable";
  const blocked = () => props.flow.blockedText(props.plan);
  const campaign = () => {
    const parts: string[] = [];
    const progress = campaignProgress(props.plan);
    if (progress !== null) parts.push(t("accountPlanLimitedSold", { sold: progress.sold, quota: progress.quota }));
    const ends = localDate(props.plan.campaign?.endAt);
    if (ends !== null) parts.push(t("accountPlanCampaignEnds", { date: ends }));
    return parts.join(" · ");
  };
  const money = (minor: number) => formatMinor(minor, props.plan.currency);
  const spoken = () =>
    [money(price().payable), periodText(props.plan), owned() ? t("accountPlanCurrent") : null, blocked(), ...props.plan.highlights]
      .filter(Boolean)
      .join(", ");
  const selected = () => props.flow.chosen()?.code === props.plan.code;
  const locked = () => !able() || props.flow.busy();
  const choose = () => {
    if (locked() || selected()) return;
    Haptics.selection();
    props.flow.choose(props.plan.code);
  };

  return (
    <View
      class={`flex-row gap-3 px-4 transition-colors duration-120 ease-out ${selected() ? "bg-primary-soft" : ""}`}
      onPress={choose}
      accessible
      role="radio"
      accessibilityLabel={props.plan.name}
      accessibilityDescription={spoken()}
      accessibilityState={{ checked: selected(), disabled: locked() }}
      testID={`plan-${props.plan.code}`}
    >
      <View class="w-5 shrink-0 pt-4">
        <If when={selected()}>
          <Icon name="check" size={20} tone="primary" />
        </If>
      </View>
      <View class="min-w-0 flex-1 flex-row flex-wrap justify-between gap-x-3 gap-y-1 py-3">
        <View class="min-w-40 flex-1 gap-1">
          <View class="flex-row flex-wrap items-center gap-2">
            <Text variant="body-strong">{props.plan.name}</Text>
            <If when={owned()}>
              <Badge label={t("accountPlanCurrent")} tone="primary" />
            </If>
          </View>
          <If when={blocked()}>{(text) => <Text variant="meta">{text()}</Text>}</If>
          <Text variant="meta" tone="muted">
            {periodText(props.plan)}
          </Text>
          <Each of={props.plan.highlights} key={(line) => line}>
            {(line) => (
              <Text variant="meta" tone="muted">
                {line()}
              </Text>
            )}
          </Each>
          <If when={campaign()}>
            {(text) => (
              <Text variant="meta" tone="warning" numeric>
                {text()}
              </Text>
            )}
          </If>
        </View>
        <View class="items-end gap-0.5">
          <Text variant="body-strong" numeric>
            {money(price().payable)}
          </Text>
          <If when={price().strike}>
            {(strike) => (
              <Text variant="meta" tone="muted" numeric class="line-through">
                {money(strike())}
              </Text>
            )}
          </If>
          <If when={price().creditApplied}>
            <Text variant="caption" tone="success" numeric>
              {t("accountPlanCreditApplied", { amount: money(props.flow.credit()) })}
            </Text>
          </If>
          <If when={price().stageLabel}>{(label) => <Badge label={label()} tone="warning" />}</If>
        </View>
      </View>
    </View>
  );
}
