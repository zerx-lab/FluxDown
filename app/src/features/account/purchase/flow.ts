// 购买的步骤：载入套餐 → 选择 → 扫码等待 → 成功。
import type { Accessor, Signal } from "nsh";
import { batch, computed, effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t, translate } from "../../../i18n";
import {
  baseSortOf,
  isSubscriptionPlan,
  normalizeReferralCode,
  ownedPriceMinor,
  planCardState,
  type PlanCardState,
  purchasablePlans,
  referralReasonKey,
  remainingSecs,
} from "../../../shared/billing";
import type { CloudOrder, CloudPlan, CloudSubscription } from "../../../shared/protocol";
import { RpcError } from "../../../shared/reducer";
import { confirm, type SheetControl, usePageHost } from "../../../shell";
import { animateNextUpdate } from "../../../theme";
import { accountErrorText, createLateReport, hostLeft } from "../form";
import { createOrderWatch } from "./watch";

interface Catalog {
  plans: readonly CloudPlan[];
  credit: number;
  currentCode: string | null;
  subscription: CloudSubscription | null;
}

export type Load = { status: "loading" } | { status: "failed"; text: string } | { status: "ready"; catalog: Catalog };

export type Step =
  | { kind: "select" }
  | { kind: "paying"; order: CloudOrder }
  /** 过期或失败，这个二维码不能再付；过期前付的款仍可能到账。 */
  | { kind: "closed"; order: CloudOrder }
  | { kind: "paid"; planName: string };

const REFERRAL_REASONS: Partial<Record<string, true>> = {
  referralCodeInvalid: true,
  referralSelfUse: true,
  referralAlreadyUsed: true,
  referralPlanExcluded: true,
};

export interface PurchaseFlow {
  load: Accessor<Load>;
  step: Accessor<Step>;
  plans: Accessor<readonly CloudPlan[]>;
  stateOf(plan: CloudPlan): PlanCardState;
  /** 不能买的原因；能买或就是当前套餐时为 null。 */
  blockedText(plan: CloudPlan): string | null;
  credit(): number;
  chosen: Accessor<CloudPlan | null>;
  choose(code: string): void;
  referral: Signal<string>;
  referralError: Signal<string | null>;
  busy: Accessor<boolean>;
  error: Accessor<string | null>;
  /** 付款剩余秒数。 */
  remaining: Accessor<number>;
  /** 正在显示的订单仍可能被扣款，还在查询。 */
  unsettled: Accessor<boolean>;
  reload(): Promise<void>;
  buy(): Promise<void>;
  /** 按过期订单的套餐重新下单；`withReferral` 为 false 时不带原来的推荐码。 */
  renew(withReferral: boolean): Promise<void>;
  /** 回到选套餐。 */
  back(): Promise<void>;
}

export function createPurchase(sheet: SheetControl): PurchaseFlow {
  const host = usePageHost();
  const rpc = host.rpc.agent;
  const cloud = () => host.data.agentField("session");
  const late = createLateReport(sheet);
  const load = signal<Load>({ status: "loading" });
  const step = signal<Step>({ kind: "select" });
  const selected = signal<string | null>(null);
  const referral = signal("");
  const referralError = signal<string | null>(null);
  const busy = signal(false);
  const error = signal<string | null>(null);

  const catalog = () => {
    const current = load();
    return current.status === "ready" ? current.catalog : null;
  };
  const plans = computed(() => purchasablePlans(catalog()?.plans ?? []));
  const stateOf = (plan: CloudPlan): PlanCardState => {
    const known = catalog();
    if (known === null) return "available";
    return planCardState(
      plan,
      known.currentCode,
      ownedPriceMinor(known.plans, known.currentCode),
      known.credit,
      known.subscription,
      baseSortOf(known.plans, known.currentCode),
    );
  };
  const blockedText = (plan: CloudPlan): string | null => {
    const state = stateOf(plan);
    if (state !== "tierBlocked" && state !== "creditBlocked") return null;
    // 有生效的会员卡时，其他卡一律不能买，与档次高低无关。
    const otherCard = isSubscriptionPlan(plan) && Boolean(catalog()?.subscription);
    return otherCard ? t("errReasonSubscriptionConflict") : t("accountPlanLowerTier");
  };
  const canBuy = (plan: CloudPlan) => ["available", "renewable"].includes(stateOf(plan));
  /** 没有选过时，给出第一个能买的。 */
  const chosen = computed(() => {
    const able = plans().filter(canBuy);
    return able.find((plan) => plan.code === selected()) ?? able[0] ?? null;
  });

  const goTo = (next: Step) => {
    if (late.closed()) return;
    animateNextUpdate();
    batch(() => {
      error.set(null);
      referralError.set(null);
      step.set(next);
    });
  };

  const watch = createOrderWatch(host, untracked(cloud)?.user.id ?? "", {
    paid(order) {
      goTo({ kind: "paid", planName: order.planName });
      Haptics.notification("success");
      // 付款已经成功；资料刷新失败时，账户页下次显示会再取一次。
      rpc.auth.refreshProfile().catch(() => null);
    },
    closed: (order) => goTo({ kind: "closed", order }),
    checked: (failure) => error.set(failure === null ? null : accountErrorText(failure)),
  });
  const shownOrder = (): CloudOrder | null => {
    const current = step();
    return current.kind === "paying" || current.kind === "closed" ? current.order : null;
  };
  const unsettled = computed(() => {
    const order = shownOrder();
    return order !== null && watch.has(order.orderNo);
  });

  const reload = async () => {
    load.set({ status: "loading" });
    try {
      // 抵扣额与当前套餐以云端为准：读不到就不报价，免得显示的价格与实际扣款不同。
      const [all, profile] = await Promise.all([rpc.plan.list(), rpc.auth.refreshProfile()]);
      load.set({
        status: "ready",
        catalog: {
          plans: all,
          credit: Math.max(0, profile.purchaseCreditMinor),
          currentCode: profile.plan || null,
          subscription: profile.activeSubscription ?? null,
        },
      });
    } catch (failure) {
      load.set({ status: "failed", text: accountErrorText(failure) });
    }
  };

  const order = async (planCode: string, code: string) => {
    if (untracked(busy)) return;
    busy.set(true);
    error.set(null);
    referralError.set(null);
    const rejectReferral = (text: string) => {
      if (late.report(t("accountPlanBuy"), text)) return;
      referralError.set(text);
      Haptics.notification("error");
    };
    try {
      if (code !== "") {
        const checked = await rpc.referral.validate({ code, planCode });
        if (!checked.valid) {
          rejectReferral(translate(referralReasonKey(checked.reason)));
          return;
        }
      }
      const deviceId = untracked(cloud)?.device.deviceId;
      // 登录在途中失效：面板顶部已有说明。
      if (deviceId === undefined) return;
      // 核对推荐码期间旧订单可能已经到账，不能再下一单。
      if (untracked(step).kind === "paid") return;
      const created = await rpc.order.create({ planCode, deviceId, ...(code === "" ? {} : { referralCode: code }) });
      if (untracked(step).kind === "paid") return;
      watch.show(created);
      goTo({ kind: "paying", order: created });
    } catch (failure) {
      if (code !== "" && failure instanceof RpcError && REFERRAL_REASONS[failure.reason ?? ""]) {
        rejectReferral(accountErrorText(failure));
        return;
      }
      const text = accountErrorText(failure);
      if (late.fail(t("accountPlanBuy"), failure, text)) return;
      error.set(text);
      Haptics.notification("error");
    } finally {
      busy.set(false);
    }
  };

  /** 已经确认过会重复扣款的订单；接着「不用推荐码继续」时不再问。 */
  let accepted: string | null = null;
  let asking = false;
  /** 离开一笔可能仍会扣款的订单之前先问。等待期间已到账时为 false。 */
  const leaveOrder = async (action: string): Promise<boolean> => {
    const current = untracked(shownOrder);
    if (current === null || asking) return false;
    if (!untracked(unsettled) || accepted === current.orderNo) return true;
    asking = true;
    const chosenAction = await confirm({
      title: t("appPurchaseLeaveTitle"),
      message: t("appPurchaseLeaveMessage"),
      actions: [{ id: "leave", label: action }],
    });
    asking = false;
    if (chosenAction === null || hostLeft(host, action)) return false;
    if (late.closed() || untracked(shownOrder)?.orderNo !== current.orderNo) return false;
    accepted = current.orderNo;
    return true;
  };

  const resumed = watch.resume();
  if (resumed !== null) step.set({ kind: resumed.closed ? "closed" : "paying", order: resumed.order });
  else void untracked(reload);

  const now = signal(Date.now());
  effect(() => {
    if (step().kind !== "paying") return;
    now.set(Date.now());
    const timer = setInterval(() => now.set(Date.now()), 1000);
    return () => clearInterval(timer);
  });

  return {
    load,
    step,
    plans,
    stateOf,
    blockedText,
    credit: () => catalog()?.credit ?? 0,
    chosen,
    choose: (code) => selected.set(code),
    referral,
    referralError,
    busy,
    error,
    remaining: () => {
      const current = step();
      return current.kind === "paying" ? Math.max(0, remainingSecs(current.order.expiresAt, now())) : 0;
    },
    unsettled,
    reload,
    async buy() {
      const plan = untracked(chosen);
      if (plan !== null) await order(plan.code, normalizeReferralCode(untracked(referral)));
    },
    async renew(withReferral) {
      if (untracked(busy) || !(await leaveOrder(t("appPurchaseRegenerate")))) return;
      const expired = untracked(shownOrder);
      if (expired !== null) await order(expired.planCode, withReferral ? (expired.referralCode ?? "") : "");
    },
    async back() {
      if (untracked(busy) || !(await leaveOrder(t("appPurchaseOther")))) return;
      watch.hide();
      goTo({ kind: "select" });
      if (untracked(load).status !== "ready") void reload();
    },
  };
}

export const periodText = (plan: CloudPlan): string =>
  isSubscriptionPlan(plan) ? t("accountPeriodDays", { days: plan.billingPeriodDays ?? 0 }) : t("accountPlanOneTime");
