// 手机与应用的语言不同，或者运行中改了语言：界面换成哪种，日期与版面按谁的写法。
import { describe, expect, test } from "nsh/test";
import { createFakeHost, type FakeHost } from "../../bridge/fake/host";
import { signedIn } from "../../features/account/__tests__/harness";
import { nodeOf } from "../../features/settings/app/__tests__/harness";
import { openFixture, type ScreenOptions } from "../../shell/__tests__/harness";

const SHELL = "../../shell/__tests__/fixtures/shell.tsx";
const ACCOUNT = "../../features/account/__tests__/fixtures/account.tsx";

/** 手机用 `language`，应用内选了 `chosen`；没选就跟随手机。 */
const phone = (language: string, chosen?: string): FakeHost =>
  createFakeHost({
    params: { systemLocales: [language], locale: chosen ?? null, prefs: chosen === undefined ? {} : { "mobile.locale": chosen } },
  });

const showing = (...languages: string[]): ScreenOptions => ({ locale: languages[0], localeSettings: { languages } });

describe("跟随手机的语言", () => {
  test("运行中改手机的语言，界面立即跟着换", async () => {
    const { app, until } = await openFixture(phone("zh-CN"), SHELL, showing("zh-CN"));
    await until("设备");
    await app.setLocaleSettings({ languages: ["de-DE", "zh-CN"] });
    await until("Geräte");
  });

  test("在系统设置里把应用语言改回默认，界面换回手机的语言", async () => {
    const fake = phone("zh-CN", "en");
    // Android 把应用自己的语言排在手机的语言前面，改回默认时去掉。
    const { app, until } = await openFixture(fake, SHELL, showing("en", "zh-CN"));
    await until("Devices");
    fake.emit("prefs.changed", { values: {} });
    await app.setLocaleSettings({ languages: ["zh-CN"] });
    await until("设备");
  });
});

describe("手机的语言不影响应用的写法", () => {
  test("手机是德语、应用选中文：到期日与同步时间按应用的写法", async () => {
    const fake = phone("de-DE", "zh");
    const core = fake.core();
    const endsAt = new Date(2099, 0, 31, 12).toISOString();
    core.replace({
      ...core.snapshot,
      session: signedIn({ activeSubscription: { planCode: "month", planName: "月卡", startsAt: "2026-11-01T00:00:00Z", endsAt } }),
      sync: {
        ...core.snapshot.sync,
        enabled: true,
        connected: true,
        dirtyKeys: [],
        lastError: null,
        lastSyncedAtUnixMs: new Date(2026, 11, 24, 12).getTime(),
      },
    });
    const { app, until } = await openFixture(fake, ACCOUNT, { ...showing("de-DE"), height: 2400 });
    await app.press("打开账户");
    await until("会员卡至 2099年1月31日");
    await until("已同步 · 2026-12-24 12:00:00");
  });

  test("手机是阿拉伯语：版面不镜像", async () => {
    const shell = await openFixture(phone("ar-EG"), "./fixtures/rightToLeft.tsx", { ...showing("ar-EG"), width: 1000 });
    await shell.until("Devices");
    expect(nodeOf(shell, "side-rail")?.frame.x).toBe(0);
  });
});
