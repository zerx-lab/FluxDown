import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import { ACCENT_CUSTOM_KEY, ACCENT_SCHEME_KEY } from "../../../../theme";
import { IOS, last, openSettings, savedPrefs } from "./harness";

describe("外观", () => {
  test("主题与主题色同时存进主机和本机", async () => {
    const shell = await openSettings({ page: "appearance" });
    const { app, fake } = shell;
    const values = () => fake.core().snapshot.preferences.values;
    await app.press("暗色");
    await app.waitUntil(() => values()["appearance.theme_mode"] === "dark");
    await app.press("id:accent-green");
    await app.waitUntil(() => values()["appearance.color_scheme"] === "green");
    expect(app.accessibility("id:accent-green")?.checked).toBe("true");
    expect(savedPrefs(shell)["appearance.color_scheme"]).toBe("green");
  });

  test("主机没有接受时回到原来的主题与主题色，各自说明原因", async () => {
    const { app, fake } = await openSettings({ page: "appearance" });
    const selected = (selector: string) => {
      const option = app.accessibility(selector);
      return option?.checked === "true" || option?.selected === true;
    };
    const reasons = () => app.texts().filter((text) => text === "操作失败，请重试。").length;
    fake.fail("agent.preferences.patch", new BridgeError("internal", "disk full"), Infinity);
    await app.press("暗色");
    await app.waitUntil(() => reasons() === 1);
    await app.press("id:accent-green");
    await app.waitUntil(() => reasons() === 2);
    // 原因要留在那里，不能因为自动重发一闪而过。
    await app.wait(1000);
    expect(reasons()).toBe(2);
    expect([selected("label:跟随系统"), selected("id:accent-blue")]).toEqual([true, true]);
    expect(fake.argsOf("agent.preferences.patch")).toHaveLength(2);
  });

  test("自定义颜色：写错时说明，写对后生效", async () => {
    const { app, fake, until, says } = await openSettings({ page: "appearance" });
    const HEX = "id:accent-hex";
    await app.press("id:accent-custom");
    await app.waitFor(HEX);
    await app.clear(HEX);
    await app.type(HEX, "#12");
    await app.submit(HEX);
    await until("请输入 6 位十六进制色值");
    expect(fake.core().snapshot.preferences.values["appearance.color_scheme"]).toBeUndefined();

    await app.clear(HEX);
    await app.type(HEX, "ff8800");
    await app.submit(HEX);
    await app.waitUntil(() => fake.core().snapshot.preferences.values["appearance.color_scheme"] === "custom");
    expect(says("请输入 6 位十六进制色值")).toBe(false);
    expect(app.accessibility("id:accent-custom")?.checked).toBe("true");
  });

  test("输入色值后改用预设色或滑杆：没采用的输入作废，不再覆盖", async () => {
    // 系统滑杆可以直接送事件。
    const { app, fake, until, says } = await openSettings({ page: "appearance", params: { ...IOS, controls: ["slider"] } });
    const HEX = "id:accent-hex";
    const WRONG = "请输入 6 位十六进制色值";
    const values = () => fake.core().snapshot.preferences.values;
    await app.press("id:accent-custom");
    await app.waitFor(HEX);
    await app.clear(HEX);
    await app.type(HEX, "#12");
    await app.submit(HEX);
    await until(WRONG);
    await app.nativeEvent("id:accent-hue", "change", { position: 0.5 });
    expect([says(WRONG), app.value(HEX)?.length]).toEqual([false, 7]);
    await app.nativeEvent("id:accent-hue", "end", { position: 0.5 });
    await app.waitUntil(() => values()[ACCENT_SCHEME_KEY] === "custom");

    const custom = values()[ACCENT_CUSTOM_KEY];
    await app.clear(HEX);
    await app.type(HEX, "ff8800");
    await app.press("id:accent-green");
    await app.waitFor(HEX, { state: "gone" });
    await app.wait(500);
    expect([values()[ACCENT_SCHEME_KEY], values()[ACCENT_CUSTOM_KEY]]).toEqual(["green", custom]);
  });

  test("速度单位只存在本机，界面上的单位随大小单位变化", async () => {
    const shell = await openSettings({ page: "appearance" });
    const { app, fake, until } = shell;
    await app.press("Mbps");
    await app.waitUntil(() => savedPrefs(shell)["mobile.speed_unit"] === "bits");
    await app.press("KiB, MiB, GiB");
    await until("MiB/s");
    expect(savedPrefs(shell)).toEqual({ "appearance.file_size_units": "iec" });
    expect(fake.argsOf("agent.preferences.patch")).toHaveLength(0);
  });
});

describe("语言", () => {
  test("选中后整个界面立即换语言，再选「跟随系统」换回来", async () => {
    // 不写明系统语言时，无头环境把应用内选定的语言当成系统语言。
    const shell = await openSettings({ page: "language", screen: { localeSettings: { languages: ["zh-CN"] } } });
    const { app, until } = shell;
    await app.press("id:language-en");
    await until("Applies right away, including notifications.");
    expect(last(shell, "locale.set")).toEqual({ tag: "en" });
    // Android 把应用自己的语言排在最前；「跟随系统」仍要写出手机的语言。
    await app.setLocaleSettings({ languages: ["en", "zh-CN"] });
    expect(app.texts("id:language-system").join()).toContain("简体中文");
    await app.setLocaleSettings({ languages: ["zh-CN"] });
    await app.press("id:language-system");
    await until("选中后立即生效");
    expect(last(shell, "locale.set")).toEqual({ tag: null });
  });

  test("iOS 写明权限弹窗的语言在系统设置里改，并能打开；安卓没有这一项", async () => {
    const ios = await openSettings({ page: "language", params: IOS });
    expect(ios.says("系统权限弹窗的语言要在系统设置里改")).toBe(true);
    await ios.app.press("打开系统设置");
    await ios.app.waitUntil(() => ios.fake.argsOf("system.openSettings").length === 1);
    expect(last(ios, "system.openSettings")).toEqual({ page: "app" });

    const android = await openSettings({ page: "language" });
    expect(android.says("系统权限弹窗")).toBe(false);
    expect(android.says("打开系统设置")).toBe(false);
  });

  test("没换成时留在原来的语言，并说明原因", async () => {
    const { app, fake, until, says } = await openSettings({ page: "language" });
    fake.fail("locale.set", new BridgeError("unavailable", "LocaleManager refused", undefined, "系统拒绝了这次更改"));
    await app.press("id:language-en");
    await until("系统拒绝了这次更改");
    expect(says("LocaleManager")).toBe(false);
    expect(says("选中后立即生效")).toBe(true);
  });
});
