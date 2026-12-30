import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge/error";
import { membershipOf, quotasOf } from "../model";
import { device, openAccount, order, plan, signedIn, user } from "./harness";

const PIXEL = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
const NOW = Date.parse("2026-12-24T00:00:00Z");
const card = (endsAt: string) => ({ planCode: "month", planName: "月卡", startsAt: "2026-11-01T00:00:00Z", endsAt });
const refused = (reason: string, code = "invalidArgument") => new BridgeError(code, "refused", { reason, retryable: false });

describe("规则", () => {
  test("会员卡到期按时间判断；没有卡时看套餐", () => {
    expect(membershipOf(signedIn({ activeSubscription: card("2027-01-01T00:00:00Z") }), NOW).kind).toBe("card");
    expect(membershipOf(signedIn({ activeSubscription: card("2026-12-01T00:00:00Z") }), NOW).kind).toBe("expired");
    expect(membershipOf(signedIn(), NOW)).toEqual({ kind: "free" });
    expect(membershipOf(signedIn({ user: { ...user, plan: "pro" } }), NOW)).toEqual({ kind: "lifetime", name: "pro" });
  });

  test("额度 0 是不限；网页会话不占设备数；没有下发的额度不列", () => {
    const quotas = quotasOf({ maxDevices: 0, maxOnlineDevices: 2 }, [device("a"), device("b", { platform: "web" })], false);
    expect(quotas).toEqual([
      { id: "devices", limit: null, used: 1 },
      { id: "online", limit: 2, used: null },
    ]);
  });
});

describe("登录", () => {
  test("空表单写在各自的框下，不发请求；密码错误写在密码框下；连点只发一次", async () => {
    const { app, fake, says } = await openAccount();
    await app.press("打开登录");
    await app.waitFor("id:signin-submit");
    await app.press("id:signin-submit");
    await app.waitUntil(() => says("请输入邮箱或 Origin ID") && says("请输入密码"));
    expect(fake.argsOf("agent.auth.login")).toHaveLength(0);

    await app.type("id:signin-account", "zero@example.com");
    await app.type("id:signin-password", "secret-pass");
    fake.fail("agent.auth.login", refused("invalidCredentials", "unauthorized"));
    await app.press("id:signin-submit");
    await app.waitUntil(() => says("邮箱或密码错误"));

    const release = fake.hold("agent.auth.login");
    await app.press("id:signin-submit");
    await app.press("id:signin-submit").catch(() => null);
    release();
    await app.waitFor("id:signin", { state: "gone" });
    expect(fake.argsOf("agent.auth.login")).toEqual([
      { account: "zero@example.com", password: "secret-pass" },
      { account: "zero@example.com", password: "secret-pass" },
    ]);
  });

  test("注册填到一半关闭面板：先问，提示里不带填写的内容；继续编辑则内容还在", async () => {
    const { app } = await openAccount();
    await app.press("打开登录");
    await app.waitFor("id:signin-register");
    await app.press("id:signin-register");
    await app.waitFor("id:signin-email");
    await app.type("id:signin-email", "zero@example.com");
    await app.type("id:signin-password", "secret-pass");
    const asked: string[] = [];
    app.onDialog((dialog) => {
      asked.push(`${dialog.title} ${dialog.message}`);
      return "继续编辑";
    });
    await app.back();
    await app.waitUntil(() => asked.length === 1);
    expect(asked[0]!.includes("secret-pass") || asked[0]!.includes("zero@example.com")).toBe(false);
    expect(app.shows("id:signin-password")).toBe(true);
  });

  test("新设备要验证码：带着密码提交；密码与验证码不进偏好和日志", async () => {
    const { app, fake, says } = await openAccount();
    fake.core().respond("agent.auth.login", () => ({ status: "deviceVerificationRequired", ttlSeconds: 600, willReplaceDevices: true }));
    fake.core().respond("agent.auth.loginVerify", () => ({ status: "ok", session: signedIn() }));
    await app.press("打开登录");
    await app.waitFor("id:signin-submit");
    await app.type("id:signin-account", "zero@example.com");
    await app.type("id:signin-password", "secret-pass");
    await app.press("id:signin-submit");
    await app.waitUntil(() => says("新设备验证") && says("将退出最久未使用的设备"));
    await app.type("id:account-code", "482913");
    await app.waitUntil(() => fake.argsOf("agent.auth.loginVerify").length === 1);
    expect(fake.argsOf("agent.auth.loginVerify")).toEqual([
      { account: "zero@example.com", password: "secret-pass", code: "482913" },
    ]);
    const stored = JSON.stringify(fake.calls.filter((call) => /^(prefs|secure|log)\./.test(call.name)));
    expect(stored.includes("secret-pass") || stored.includes("482913")).toBe(false);
  });
});

describe("登录失效", () => {
  test("正在填写时失效：说明原因，重新登录后内容还在", async () => {
    const { app, revoke, says } = await openAccount({ session: signedIn() });
    app.onDialog((dialog) => (dialog.message?.includes("密码已被修改") ? "登录" : null));
    await app.press("打开账户");
    await app.waitFor("id:account-nickname");
    await app.press("id:account-nickname");
    await app.waitFor("id:nickname-field");
    await app.type("id:nickname-field", "一");
    revoke("passwordChanged");
    await app.waitUntil(() => says("这里填写的内容会保留"));
    // 系统确认框在下一步操作里才会得到回答。
    await app.wait(50);
    await app.waitFor("id:signin-password");
    await app.type("id:signin-password", "secret-pass");
    await app.press("id:signin-submit");
    await app.waitFor("id:signin", { state: "gone" });
    expect(app.value("id:nickname-field")).toBe("零一");
    expect(says("这里填写的内容会保留")).toBe(false);
  });

  test("叠在账户面板上的登录面板：关闭前先问，继续编辑则内容还在", async () => {
    const { app, revoke, says } = await openAccount({ session: signedIn() });
    const asked: string[] = [];
    app.onDialog((dialog) => {
      if (dialog.message?.includes("密码已被修改")) return "登录";
      asked.push(dialog.message ?? "");
      return "继续编辑";
    });
    await app.press("打开账户");
    await app.waitFor("id:account-nickname");
    await app.press("id:account-nickname");
    await app.waitFor("id:nickname-field");
    revoke("passwordChanged");
    await app.waitUntil(() => says("这里填写的内容会保留"));
    // 系统确认框在下一步操作里才会得到回答。
    await app.wait(50);
    await app.waitFor("id:signin-password");
    await app.type("id:signin-password", "secret-pass");
    await app.back();
    await app.waitUntil(() => asked.length === 1);
    expect(asked[0]).not.toContain("secret-pass");
    expect(app.shows("id:signin-password")).toBe(true);
  });

  test("自己退出不提示失效；确认框写明影响哪台机器", async () => {
    const { app, fake, says } = await openAccount({ session: signedIn() });
    const seen: string[] = [];
    app.onDialog((dialog) => {
      seen.push(dialog.message ?? "");
      return "退出登录";
    });
    await app.press("打开账户");
    await app.waitFor("id:account-sign-out");
    await app.press("id:account-sign-out");
    await app.waitFor("role:button[登录]");
    expect(fake.argsOf("agent.auth.logout")).toHaveLength(1);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toContain("局域网配对的设备都会保留");
    expect(says("已退出登录")).toBe(false);
  });
});

describe("账户页", () => {
  test("会员到期写明日期；注销要密码并再次确认，密码错误写在框下", async () => {
    const { app, fake, says } = await openAccount({ session: signedIn({ activeSubscription: card("2026-01-31T04:00:00Z") }) });
    app.onDialog(() => "注销账号");
    await app.press("打开账户");
    await app.waitUntil(() => says("到期"));
    await app.press("id:account-delete");
    await app.waitFor("id:account-current-password");
    await app.press("id:delete-account-submit");
    await app.waitUntil(() => says("请输入密码"));
    expect(fake.argsOf("agent.profile.deleteAccount")).toHaveLength(0);
    await app.type("id:account-current-password", "wrong-pass");
    fake.fail("agent.profile.deleteAccount", refused("wrongPassword"));
    await app.press("id:delete-account-submit");
    await app.waitUntil(() => says("当前密码错误"));
    await app.press("id:delete-account-submit");
    await app.waitFor("role:button[登录]");
    expect(fake.argsOf("agent.profile.deleteAccount")[1]).toEqual({ currentPassword: "wrong-pass" });
  });

  test("Origin ID 随机生成失败后，重试会重新生成", async () => {
    const { app, fake } = await openAccount({ session: signedIn() });
    fake.core().respond("agent.profile.randomOriginId", () => ({ originId: 654321 }));
    fake.core().respond("agent.profile.checkOriginId", () => ({ available: true }));
    fake.fail("agent.profile.randomOriginId", new BridgeError("timeout", "no answer", null));
    await app.press("打开账户");
    await app.waitFor("id:account-origin-id");
    await app.press("id:account-origin-id");
    await app.waitFor("id:origin-id-field");
    await app.press("label:随机推荐一个");
    await app.waitFor("id:origin-id-retry");
    await app.press("id:origin-id-retry");
    await app.waitUntil(() => app.value("id:origin-id-field") === "654321");
    expect(fake.argsOf("agent.profile.randomOriginId")).toHaveLength(2);
  });

  test("头像：两指放大后复位，再用按钮移动，按源图比例提交裁剪框", async () => {
    const { app, fake, says } = await openAccount({
      session: signedIn(),
      picked: { token: "a", dataUrl: PIXEL, width: 2000, height: 1000 },
    });
    fake.core().respond("agent.profile.setAvatar", () => signedIn());
    await app.press("打开账户");
    await app.waitFor("id:account-avatar");
    await app.press("id:account-avatar");
    await app.waitFor("id:avatar-viewport");
    await app.touch([
      { id: 1, actions: [{ type: "down", target: "id:avatar-viewport", position: { x: 140, y: 160 } }, { type: "move", position: { x: 100, y: 160 } }, { type: "up" }] },
      { id: 2, actions: [{ type: "down", target: "id:avatar-viewport", position: { x: 180, y: 160 } }, { type: "move", position: { x: 220, y: 160 } }, { type: "up" }] },
    ]);
    await app.waitUntil(() => says("3.0×"));
    await app.press("id:avatar-reset");
    await app.waitUntil(() => says("1.0×"));
    await app.press("label:图片右移");
    await app.press("id:avatar-crop-submit");
    await app.waitFor("id:avatar-crop", { state: "gone" });
    const [{ crop }] = fake.argsOf<{ crop: { x: number; y: number; size: number } }>("agent.profile.setAvatar");
    expect(crop.size).toBe(1);
    expect(crop.y).toBe(0);
    expect(crop.x).toBeCloseTo(0.2, 5);
  });
});

describe("购买", () => {
  const load = (fake: Awaited<ReturnType<typeof openAccount>>["fake"]) => {
    fake.core().respond("agent.plan.list", () => [plan("pro", { name: "专业版" })]);
  };

  test("下单一次；付款成功后停止查询", async () => {
    const { app, fake, says } = await openAccount({ session: signedIn() });
    load(fake);
    let status = "pending";
    fake.core().respond("agent.order.create", () => order("n1"));
    fake.core().respond("agent.order.get", () => order("n1", { status }));
    await app.press("打开账户");
    await app.waitFor("id:account-purchase");
    await app.press("id:account-purchase");
    await app.waitUntil(() => says("立即购买 ¥99.00"));
    const release = fake.hold("agent.order.create");
    await app.press("id:purchase-buy");
    await app.press("id:purchase-buy").catch(() => null);
    release();
    await app.waitUntil(() => says("用另一台设备上的微信扫码"));
    expect(fake.argsOf("agent.order.create")).toEqual([{ planCode: "pro", deviceId: "dev-手机" }]);
    status = "paid";
    await app.waitFor("id:purchase-done", { timeout: 8000 });
  });

  test("订单过期后按原套餐重新生成", async () => {
    const { app, fake } = await openAccount({ session: signedIn() });
    load(fake);
    let made = 0;
    fake.core().respond("agent.order.create", () => order(`n${(made += 1)}`));
    fake.core().respond("agent.order.get", (params) => {
      const { orderNo } = params as { orderNo: string };
      return order(orderNo, { status: orderNo === "n1" ? "expired" : "pending" });
    });
    await app.press("打开账户");
    await app.waitFor("id:account-purchase");
    await app.press("id:account-purchase");
    await app.waitFor("id:purchase-buy");
    await app.press("id:purchase-buy");
    await app.waitFor("id:purchase-renew");
    app.onDialog(() => "重新生成");
    await app.press("id:purchase-renew");
    await app.waitFor("id:purchase-share");
    expect(made).toBe(2);
  });

  test("商店版没有购买、续费与价格，仍显示到期时间", async () => {
    const { app, says } = await openAccount({ entry: "store", session: signedIn({ activeSubscription: card("2099-01-31T04:00:00Z") }) });
    await app.press("打开账户");
    await app.waitUntil(() => says("会员卡至"));
    expect(app.shows("id:account-purchase")).toBe(false);
    for (const word of ["购买", "续费", "升级", "¥"]) expect(says(word)).toBe(false);
  });
});
