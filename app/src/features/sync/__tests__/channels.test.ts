import { describe, expect, test } from "nsh/test";
import type { CloudNotifyOverviewDto } from "../../../shared/protocol";
import { openSync } from "./harness";

const cloud: CloudNotifyOverviewDto = {
  enabled: true,
  maxChannels: 0,
  accountEmail: "zero@example.com",
  usage: { dailyUsed: 0, dailyLimit: 0, monthlyUsed: 0, monthlyLimit: 0, dailyResetAt: "2026-12-25T00:00:00Z", monthlyResetAt: "2027-01-01T00:00:00Z" },
  channels: [],
};
const catalog = [
  { kind: "email", available: true },
  { kind: "telegram", available: true },
];
const bind = (expiresInMs: number) => ({ code: "abc", deepLink: "https://t.me/bot?start=abc", expiresAt: new Date(Date.now() + expiresInMs).toISOString() });

describe("通知渠道", () => {
  test("邮件：其他地址验证后才加入，保存带上全部收件地址", async () => {
    const { app, fake } = await openSync({ push: { catalog, overview: cloud } });
    const core = fake.core();
    core.respond("agent.cloudNotify.sendEmailCode", () => ({ resendAfterSecs: 60, expiresInSecs: 600 }));
    core.respond("agent.cloudNotify.verifyEmail", () => ({ ok: true }));
    core.respond("agent.cloudNotify.createChannel", () => ({}));
    await app.press("打开推送");
    await app.waitFor("id:push-add-email");
    await app.press("id:push-add-email");
    await app.waitFor("id:push-email-add");
    await app.press("id:push-email-add");
    await app.waitFor("id:push-email-address");
    await app.type("id:push-email-address", "team@example.com");
    await app.press("id:push-email-send");
    await app.waitFor("id:push-email-code");
    await app.type("id:push-email-code", "123456");
    await app.waitFor("id:push-email-code", { state: "gone" });
    await app.press("id:push-channel-save");
    await app.waitFor("id:push-channel-save", { state: "gone" });
    expect(fake.argsOf("agent.cloudNotify.verifyEmail")).toEqual([{ address: "team@example.com", code: "123456" }]);
    expect(fake.argsOf("agent.cloudNotify.createChannel")).toEqual([
      { kind: "email", name: "邮件", events: ["task.completed", "task.failed"], addresses: ["zero@example.com", "team@example.com"] },
    ]);
  });

  test("邮件：还没加完的收件地址不会在保存时悄悄丢掉", async () => {
    const { app, fake, says } = await openSync({ push: { catalog, overview: cloud } });
    fake.core().respond("agent.cloudNotify.createChannel", () => ({}));
    await app.press("打开推送");
    await app.waitFor("id:push-add-email");
    await app.press("id:push-add-email");
    await app.waitFor("id:push-email-add");
    await app.press("id:push-email-add");
    await app.waitFor("id:push-email-address");
    await app.type("id:push-email-address", "team@example.com");
    await app.press("id:push-channel-save");
    await app.waitUntil(() => says("这个地址还没有添加"));
    expect(fake.argsOf("agent.cloudNotify.createChannel")).toHaveLength(0);
  });

  test("Telegram：有效期已过但云端说已绑定，仍算连接成功", async () => {
    const { app, fake } = await openSync({ push: { catalog, overview: cloud } });
    const core = fake.core();
    core.respond("agent.cloudNotify.telegramBindStart", () => bind(-1000));
    core.respond("agent.cloudNotify.telegramBindStatus", () => ({ status: "bound" }));
    core.respond("agent.cloudNotify.refresh", () => core.snapshot.cloudNotify);
    await app.press("打开推送");
    await app.waitFor("id:push-add-telegram");
    await app.press("id:push-add-telegram");
    await app.waitFor("id:push-telegram-open");
    await app.waitFor("id:push-telegram-open", { state: "gone", timeout: 6000 });
    expect(fake.argsOf("agent.cloudNotify.refresh")).toHaveLength(1);
  });

  test("Telegram：过期后停止询问，可重新获取", async () => {
    const { app, fake } = await openSync({ push: { catalog, overview: cloud } });
    const core = fake.core();
    core.respond("agent.cloudNotify.telegramBindStart", () => bind(-1000));
    core.respond("agent.cloudNotify.telegramBindStatus", () => ({ status: "pending" }));
    await app.press("打开推送");
    await app.waitFor("id:push-add-telegram");
    await app.press("id:push-add-telegram");
    await app.waitFor("id:push-telegram-retry", { timeout: 6000 });
    core.respond("agent.cloudNotify.telegramBindStart", () => bind(600_000));
    await app.press("id:push-telegram-retry");
    await app.waitFor("id:push-telegram-open");
    expect(fake.argsOf("agent.cloudNotify.telegramBindStart")).toHaveLength(2);
    expect(fake.argsOf("agent.cloudNotify.telegramBindStatus")).toHaveLength(1);
  });
});
