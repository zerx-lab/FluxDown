// 套餐与额度。购买入口由 `purchaseSlot` 登记，商店版没有，这里只显示现状。
import type { JSX } from "nsh";
import { fmt, t } from "../../i18n";
import { badgeText } from "../../shared/account";
import type { AgentSessionDto } from "../../shared/protocol";
import { cloudPresenceKnown } from "../../shared/settings";
import { usePageHost } from "../../shell";
import { Badge, Row, Section } from "../../ui";
import { type Membership, membershipOf, type Quota, type QuotaId, quotasOf } from "./model";
import { purchaseEntry } from "./purchaseSlot";

const QUOTA_TITLES = {
  devices: "appAccountQuotaDevices",
  online: "appAccountQuotaOnline",
  pushMonthly: "appAccountQuotaPush",
  pushChannels: "appAccountQuotaChannels",
} as const satisfies Record<QuotaId, string>;

function quotaText(quota: Quota): string {
  if (quota.limit === null) return quota.used === null ? t("cloudNotifyUsageUnlimited") : t("appAccountUsedNoLimit", { used: quota.used });
  return quota.used === null ? String(quota.limit) : `${quota.used} / ${quota.limit}`;
}

const planName = (membership: Membership): string => (membership.kind === "free" ? t("appAccountPlanFree") : membership.name);

function planState(membership: Membership): string {
  switch (membership.kind) {
    case "free":
      return t("appAccountPlanFreeText");
    case "lifetime":
      return t("appAccountPlanLifetime");
    case "card":
      return t("accountSubscriptionUntil", { date: fmt.date(membership.endsAt / 1000) });
    case "expired":
      return t("appAccountPlanExpired", { date: fmt.date(membership.endsAt / 1000) });
  }
}

export function PlanSection(props: { session: AgentSessionDto }): JSX.Element {
  const { data } = usePageHost();
  const membership = () => membershipOf(props.session, Date.now());
  const quotas = () =>
    quotasOf(
      props.session.entitlements,
      data.agentField("cloudDevices") ?? [],
      cloudPresenceKnown(data.agentField("cloudConnection"), !data.readonly()),
    );
  const badge = () => {
    const plan = props.session.currentPlan;
    return plan === null ? null : badgeText(plan, props.session.user.membershipOrdinal);
  };
  const entry = purchaseEntry();
  return (
    <Section title={t("appAccountPlanTitle")}>
      <Row
        title={planName(membership())}
        description={planState(membership())}
        icon={membership().kind === "expired" ? "clock" : "crown"}
        trailing={<If when={badge()}>{(text) => <Badge label={text()} tone="primary" />}</If>}
        testID="account-plan"
      />
      {entry === null ? null : <entry.Row membership={membership()} readOnly={data.readonly()} />}
      <Each of={quotas()} key={(quota) => quota.id}>
        {(quota) => <Row title={t(QUOTA_TITLES[quota().id])} value={quotaText(quota())} testID={`quota-${quota().id}`} />}
      </Each>
    </Section>
  );
}
