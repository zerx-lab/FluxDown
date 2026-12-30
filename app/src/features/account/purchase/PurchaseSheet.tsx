// 选套餐与扫码付款。微信不识别从相册选取的付款码，所以引导用另一台设备扫，并能把二维码发过去。
import type { JSX } from "nsh";
import { effect, Image, signal, untracked, View } from "nsh";
import { isCancelled, native } from "../../../bridge";
import { t } from "../../../i18n";
import { cardPlans, formatCountdown, formatMinor, lifetimePlans, payableMinor, isSubscriptionPlan } from "../../../shared/billing";
import type { CloudOrder } from "../../../shared/protocol";
import { OfflineNotice, reasonOf, type SheetControl, usePageHost } from "../../../shell";
import { Banner, Button, EmptyState, Field, Section, Sheet, Skeleton, Text } from "../../../ui";
import { trackUser } from "../AccountSheet";
import { accountBlocked } from "../form";
import { Reauth } from "../Reauth";
import { createPurchase, type PurchaseFlow } from "./flow";
import { PlanRow } from "./PlanRow";

/** 图片自带白底与留白。 */
const QR_SIZE = 240;

export function PurchaseSheet(props: { sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  trackUser(() => props.sheet.onClose());
  const flow = createPurchase(props.sheet);
  const { step } = flow;

  const blocked = accountBlocked(host);
  const title = () => (step().kind === "select" ? t("accountPlanDialogTitle") : t("accountPlanPayingTitle"));
  const buyLabel = () => {
    const plan = flow.chosen();
    if (plan === null) return t("accountPlanBuy");
    const price = formatMinor(payableMinor(plan, isSubscriptionPlan(plan) ? 0 : flow.credit()), plan.currency);
    return `${flow.stateOf(plan) === "renewable" ? t("accountRenew") : t("accountPlanBuy")} ${price}`;
  };

  return (
    <Sheet
      {...props.sheet}
      size="full"
      title={title()}
      footer={
        <>
          <If when={step().kind === "select" && flow.plans().length > 0}>
            <Button
              block
              label={buyLabel()}
              busy={flow.busy()}
              disabled={blocked() || flow.chosen() === null}
              onPress={() => void flow.buy()}
              testID="purchase-buy"
            />
          </If>
          <If when={step().kind === "paying"}>
            <Button block variant="secondary" label={t("appPurchaseOther")} onPress={() => void flow.back()} testID="purchase-back" />
          </If>
          <If when={step().kind === "closed"}>
            <Button
              block
              label={flow.referralError() === null ? t("appPurchaseRegenerate") : t("appPurchaseWithoutReferral")}
              busy={flow.busy()}
              disabled={blocked()}
              onPress={() => void flow.renew(flow.referralError() === null)}
              testID="purchase-renew"
            />
            <Button
              block
              variant="ghost"
              label={t("appPurchaseOther")}
              disabled={flow.busy()}
              onPress={() => void flow.back()}
              testID="purchase-back"
            />
          </If>
          <If when={step().kind === "paid"}>
            <Button block label={t("appPurchaseDone")} onPress={() => props.sheet.onClose()} testID="purchase-done" />
          </If>
        </>
      }
      testID="purchase"
    >
      <Reauth />
      <OfflineNotice />
      <If when={flow.error()}>{(text) => <Banner tone="error" title={text()} />}</If>
      <If when={step().kind === "select"}>
        <Select flow={flow} />
      </If>
      <If when={orderOf(flow, "paying")}>{(order) => <Paying order={order()} remaining={flow.remaining()} />}</If>
      <If when={step().kind === "closed"}>
        <EmptyState
          icon="qr-code"
          title={t("appPurchaseExpired")}
          message={flow.unsettled() ? t("appPurchaseExpiredMessage") : t("appPurchaseNotFoundMessage")}
        />
        <If when={flow.referralError()}>
          {(text) => <Banner tone="warning" title={text()} message={t("appPurchaseReferralGone")} />}
        </If>
      </If>
      <If when={paidPlan(flow)}>
        {(name) => <EmptyState icon="circle-check" title={t("accountPlanPaidSuccess")} message={name()} />}
      </If>
    </Sheet>
  );
}

function orderOf(flow: PurchaseFlow, kind: "paying"): CloudOrder | null {
  const step = flow.step();
  return step.kind === kind ? step.order : null;
}

function paidPlan(flow: PurchaseFlow): string | null {
  const step = flow.step();
  return step.kind === "paid" ? step.planName : null;
}

function Select(props: { flow: PurchaseFlow }): JSX.Element {
  const { flow } = props;
  const failure = () => {
    const load = flow.load();
    return load.status === "failed" ? load.text : null;
  };
  const groups = () =>
    [
      { id: "lifetime", title: t("accountPurchaseGroupLifetime"), plans: lifetimePlans(flow.plans()) },
      { id: "cards", title: t("accountPurchaseGroupCards"), plans: cardPlans(flow.plans()) },
    ].filter((group) => group.plans.length > 0);
  return (
    <>
      <If when={flow.load().status === "loading"}>
        <View class="gap-3 self-stretch" accessible accessibilityLabel={t("accountPlanDialogTitle")} accessibilityState={{ busy: true }}>
          <Skeleton height={96} />
          <Skeleton height={96} />
        </View>
      </If>
      <If when={failure()}>
        {(text) => (
          <EmptyState
            icon="cloud-off"
            title={t("accountPlanLoadFailed")}
            message={text()}
            actions={[{ label: t("accountDevicesRetry"), onPress: () => void flow.reload() }]}
          />
        )}
      </If>
      <If when={flow.load().status === "ready" && flow.plans().length === 0}>
        <EmptyState icon="crown" title={t("accountPlanEmpty")} />
      </If>
      <Each of={groups()} key={(group) => group.id}>
        {(group) => (
          <Section title={group().title}>
            <Each of={group().plans} key={(plan) => plan.code}>
              {(plan) => <PlanRow plan={plan()} flow={flow} />}
            </Each>
          </Section>
        )}
      </Each>
      <If when={flow.chosen()}>
        <Field
          label={t("accountPlanReferralCodePlaceholder")}
          kind="code"
          value={flow.referral()}
          onChange={(value) => {
            flow.referral.set(value.toUpperCase());
            flow.referralError.set(null);
          }}
          error={flow.referralError()}
          disabled={flow.busy()}
          testID="purchase-referral"
        />
      </If>
    </>
  );
}

function Paying(props: { order: CloudOrder; remaining: number }): JSX.Element {
  const image = signal<string | null>(null);
  const drawFailure = signal<string | null>(null);
  const shareFailure = signal<string | null>(null);
  const sharing = signal(false);
  const code = () => props.order.codeUrl;
  const draw = () => {
    const text = untracked(code);
    drawFailure.set(null);
    if (!text) {
      drawFailure.set(t("appPurchaseQrFailed"));
      return;
    }
    native.qr.encode({ text }).then(
      ({ dataUrl }) => image.set(dataUrl),
      (error: unknown) => drawFailure.set(reasonOf(error)),
    );
  };
  effect(() => {
    code();
    untracked(() => {
      shareFailure.set(null);
      draw();
    });
  });
  const share = async () => {
    const text = code();
    if (!text || sharing()) return;
    sharing.set(true);
    shareFailure.set(null);
    try {
      await native.qr.share({ text, name: t("appPurchaseQrName") });
    } catch (error) {
      if (!isCancelled(error)) shareFailure.set(reasonOf(error));
    } finally {
      sharing.set(false);
    }
  };
  return (
    <View class="items-center gap-4 self-stretch">
      <View class="items-center gap-1">
        <Text variant="title" numeric>
          {formatMinor(props.order.amountMinor, props.order.currency)}
        </Text>
        <Text tone="muted">{props.order.planName}</Text>
      </View>
      <If
        when={drawFailure()}
        else={
          <View class="overflow-hidden rounded-control" style={{ width: QR_SIZE, height: QR_SIZE }}>
            <If when={image()} else={<Skeleton width={QR_SIZE} height={QR_SIZE} />}>
              {(src) => <Image src={src()} style={{ width: QR_SIZE, height: QR_SIZE }} accessibilityLabel={t("appPurchaseQrName")} testID="purchase-qr" />}
            </If>
          </View>
        }
      >
        {(reason) => (
          <EmptyState
            icon="qr-code"
            title={t("appApiQrFailed")}
            message={reason()}
            // 订单没有付款码时重画没有用，只能重新选择套餐。
            actions={code() ? [{ label: t("mobileRetry"), onPress: draw }] : undefined}
          />
        )}
      </If>
      <View class="items-center gap-1">
        <Text align="center">{t("appPurchaseScan")}</Text>
        <Text variant="meta" tone="muted" numeric align="center">
          {t("appPurchaseTimeLeft", { time: formatCountdown(props.remaining) })}
        </Text>
      </View>
      <If when={shareFailure()}>
        {(reason) => <Banner tone="error" title={t("appShareFailed")} message={reason()} />}
      </If>
      <Button variant="secondary" icon="share-2" label={t("appPurchaseShare")} busy={sharing()} onPress={() => void share()} testID="purchase-share" />
      <Text variant="caption" tone="muted" selectable>
        {t("accountPlanOrderNo", { orderNo: props.order.orderNo })}
      </Text>
    </View>
  );
}
