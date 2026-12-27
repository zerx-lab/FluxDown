// 账户页套餐分组里的购买入口。
import type { JSX } from "nsh";
import { t } from "../../../i18n";
import { router } from "../../../shell";
import { Row } from "../../../ui";
import type { Membership } from "../model";

export function PurchaseRow(props: { membership: Membership; readOnly: boolean }): JSX.Element {
  const renews = () => props.membership.kind === "card" || props.membership.kind === "expired";
  return (
    <Row
      title={renews() ? t("accountRenew") : t("accountPlanUpgrade")}
      tone="primary"
      icon="crown"
      readOnly={props.readOnly}
      onPress={() => router.present({ name: "purchase" })}
      testID="account-purchase"
    />
  );
}
