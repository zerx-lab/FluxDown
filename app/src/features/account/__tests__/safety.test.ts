// 换主机、面板收起与迟到的付款：操作不落到另一台主机，结果不丢，也不引导重复付款。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge/error";
import type { FakeHost } from "../../../bridge/fake/host";
import type { CloudOrder } from "../../../shared/protocol";
import { openAccount, order, plan, signedIn } from "./harness";

const card = { planCode: "month", planName: "月卡", startsAt: "2026-11-01T00:00:00Z", endsAt: "2099-01-01T00:00:00Z" };

/** 「书房 NAS」登录着同一个账号；返回它收到的写操作。 */
function signInNas(fake: FakeHost): string[] {
  const core = fake.core("nas");
  const received: string[] = [];
  core.replace({ ...core.snapshot, session: signedIn(), cloudConnection: { state: "connected" }, cloudDevices: fake.core().snapshot.cloudDevices });
  for (const method of ["agent.auth.logout", "agent.profile.deleteAccount", "agent.profile.changePassword", "agent.device.delete"]) {
    core.respond(method, () => {
      received.push(method);
      return { ok: true };
    });
  }
  return received;
}

/** 打开账户页；弹出确认框后先换到 NAS，再选 `answer`。 */
async function openThenSwitch(answer: string) {
  const opened = await openAccount({ session: signedIn(), pushWhileAsking: true });
  const received = signInNas(opened.fake);
  // 确认框开着时每来一次推送都会再问一遍同一个框；只换一次主机。
  let answering: Promise<string> | undefined;
  opened.app.onDialog(() => (answering ??= opened.moveToNas().then(() => answer)));
  await opened.app.press("打开账户");
  return { ...opened, received };
}

describe("换主机", () => {
  test("确认退出时已换主机：两台都不退出，并说明哪台没有执行", async () => {
    const { app, fake, says, received } = await openThenSwitch("退出登录");
    await app.waitFor("id:account-sign-out");
    await app.press("id:account-sign-out");
    await app.waitUntil(() => says("「退出登录」没有执行"));
    expect(received).toEqual([]);
    expect(fake.argsOf("agent.auth.logout")).toHaveLength(0);
  });

  test("确认注销时已换主机：不发请求，面板关闭", async () => {
    const { app, fake, says, received } = await openThenSwitch("注销账号");
    await app.waitFor("id:account-delete");
    await app.press("id:account-delete");
    await app.waitFor("id:account-current-password");
    await app.type("id:account-current-password", "secret-pass");
    await app.press("id:delete-account-submit");
    await app.waitUntil(() => says("「注销账号」没有执行"));
    await app.waitFor("id:delete-account", { state: "gone" });
    expect(received).toEqual([]);
    expect(fake.argsOf("agent.profile.deleteAccount")).toHaveLength(0);
  });
});

test("远端主机断开：横幅写出它的名称；重连中没有「重试」，已断开才有，按下后恢复", async () => {
  const { app, fake, says, until } = await openAccount({ hostId: "nas", session: signedIn() });
  await app.press("打开账户");
  await app.waitFor("id:account-sign-out");
  fake.core("nas").disconnect();
  await until("与「书房 NAS」的连接断开了，正在重连");
  expect(app.shows("role:button[重试]")).toBe(false);
  fake.core("nas").crash({ code: "unavailable", message: "connection reset" });
  await until("「书房 NAS」已断开");
  await app.press("role:button[重试]");
  await app.waitUntil(() => !says("「书房 NAS」已断开"));
  expect(app.shows("id:account-sign-out")).toBe(true);
});

describe("面板收起后失败", () => {
  const submitPassword = async (error: BridgeError, away: (opened: Awaited<ReturnType<typeof openAccount>>) => Promise<void>) => {
    const opened = await openAccount({ session: signedIn() });
    const { app, fake } = opened;
    signInNas(fake);
    await app.press("打开账户");
    await app.waitFor("id:account-password");
    await app.press("id:account-password");
    await app.waitFor("id:account-current-password");
    await app.type("id:account-current-password", "old-pass-123");
    await app.type("id:account-new-password", "new-pass-123");
    await app.type("id:account-confirm-password", "new-pass-123");
    const release = fake.hold("agent.profile.changePassword");
    fake.fail("agent.profile.changePassword", error);
    await app.press("id:password-submit");
    await app.waitUntil(() => fake.argsOf("agent.profile.changePassword").length === 1);
    await away(opened);
    await app.waitFor("id:account-current-password", { state: "gone" });
    release();
    return opened;
  };

  test("提示条写明是哪个操作和原因", async () => {
    const wrong = new BridgeError("invalidArgument", "wrong", { reason: "wrongPassword", retryable: false });
    const { app, says } = await submitPassword(wrong, ({ app }) => app.back());
    await app.waitUntil(() => says("「修改密码」没有完成：当前密码错误"));
  });

  test("途中换了主机又没有等到答复：写明是哪台主机、结果不确定", async () => {
    const { app, says } = await submitPassword(new BridgeError("timeout", "no answer", null), ({ moveToNas }) => moveToNas());
    await app.waitUntil(() => says("无法确认「修改密码」是否完成"));
  });
});

describe("付款", () => {
  const openPurchase = async (orders: Record<string, Partial<CloudOrder>>, session = signedIn()) => {
    const opened = await openAccount({ session });
    const { app, fake } = opened;
    const core = fake.core();
    let made = 0;
    core.respond("agent.plan.list", () => [plan("pro", { name: "专业版" })]);
    core.respond("agent.order.create", () => {
      made += 1;
      return order(`n${made}`, orders[`n${made}`]);
    });
    core.respond("agent.order.get", (params) => {
      const { orderNo } = params as { orderNo: string };
      return order(orderNo, orders[orderNo]);
    });
    await app.press("打开账户");
    await app.waitFor("id:account-purchase");
    await app.press("id:account-purchase");
    await app.waitFor("id:purchase-buy");
    return { ...opened, made: () => made };
  };

  test("过期后才到账：转为成功，期间不说没有付款", async () => {
    const orders: Record<string, Partial<CloudOrder>> = { n1: {} };
    const { app, says } = await openPurchase(orders);
    await app.press("id:purchase-buy");
    await app.waitFor("id:purchase-back");
    orders.n1 = { status: "expired" };
    await app.waitFor("id:purchase-renew", { timeout: 8000 });
    expect(says("如果刚付过款，请稍等，不要重复付款")).toBe(true);
    expect(says("没有付款")).toBe(false);
    orders.n1 = { status: "paid" };
    await app.waitFor("id:purchase-done", { timeout: 8000 });
  });

  test("重新生成先确认；取消就不下单；换了新码后旧订单到账仍算成功", async () => {
    const orders: Record<string, Partial<CloudOrder>> = { n1: { status: "expired" }, n2: {} };
    const { app, says, made } = await openPurchase(orders);
    let answer = "取消";
    const asked: string[] = [];
    app.onDialog((dialog) => {
      asked.push(`${dialog.title}${dialog.message}`);
      return answer;
    });
    await app.press("id:purchase-buy");
    await app.waitFor("id:purchase-renew");
    await app.press("id:purchase-renew");
    await app.waitUntil(() => asked.length === 1);
    expect(asked[0]).toContain("旧付款码仍可能扣款");
    expect(made()).toBe(1);
    answer = "重新生成";
    await app.press("id:purchase-renew");
    await app.waitFor("id:purchase-share");
    expect(made()).toBe(2);
    orders.n1 = { status: "paid" };
    await app.waitFor("id:purchase-done", { timeout: 8000 });
    expect(says("专业版")).toBe(true);
  });

  test("付款中重新选择套餐也先确认", async () => {
    const { app } = await openPurchase({ n1: {} });
    let answer = "取消";
    let asked = 0;
    app.onDialog(() => {
      asked += 1;
      return answer;
    });
    await app.press("id:purchase-buy");
    await app.waitFor("id:purchase-back");
    await app.press("id:purchase-back");
    await app.waitUntil(() => asked === 1);
    expect(app.shows("id:purchase-buy")).toBe(false);
    answer = "重新选择套餐";
    await app.press("id:purchase-back");
    await app.waitFor("id:purchase-buy");
  });

  test("重新生成时推荐码已失效：过期页写明原因，可以不用推荐码继续", async () => {
    const { app, fake, says, made } = await openPurchase({ n1: { status: "expired", referralCode: "ABCD" }, n2: {} });
    let valid = true;
    fake.core().respond("agent.referral.validate", () => (valid ? { valid: true } : { valid: false, reason: "not_found" }));
    app.onDialog(() => "重新生成");
    await app.type("id:purchase-referral", "abcd");
    await app.press("id:purchase-buy");
    await app.waitFor("id:purchase-renew");
    valid = false;
    await app.press("id:purchase-renew");
    await app.waitUntil(() => says("不用推荐码继续") && says("推荐码已不能再用"));
    expect(made()).toBe(1);
    await app.press("id:purchase-renew");
    await app.waitFor("id:purchase-share");
    expect(fake.argsOf("agent.order.create")[1]).toEqual({ planCode: "pro", deviceId: "dev-手机" });
  });

  test("有生效的会员卡时，更高的卡写成已有其他会员卡，不写成低于当前套餐", async () => {
    const { app, fake } = await openAccount({ session: signedIn({ activeSubscription: card }) });
    fake.core().respond("agent.plan.list", () => [
      plan("month", { name: "月卡", billingPeriodDays: 30, priceMinor: 990, sort: 10 }),
      plan("year", { name: "年卡", billingPeriodDays: 365, sort: 20 }),
    ]);
    await app.press("打开账户");
    await app.waitFor("id:account-purchase");
    await app.press("id:account-purchase");
    await app.waitFor("id:plan-year");
    const shown = app.texts("id:plan-year").join("|");
    expect(shown).toContain("已有其他生效中的会员卡");
    expect(shown.includes("低于当前套餐")).toBe(false);
  });
});
