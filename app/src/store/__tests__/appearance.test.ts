import { signal } from "nsh";
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../bridge";
import { customAccent, presetAccent } from "../../theme";
import { Appearance } from "../appearance";
import { saveFailure } from "../saveFailure";
import type { TestStore } from "./harness";
import { settle, storeOn, withClock } from "./harness";

const MODE = "appearance.theme_mode";
const SCHEME = "appearance.color_scheme";
const CUSTOM = "appearance.custom_color";
const PATCH = "agent.preferences.patch";

/** 主机答复说存不进去。 */
const refused = new BridgeError("internal", "disk full");
/** 没有等到答复。 */
const lost = new BridgeError("unavailable", "connection closed", { retryable: true });

/** 主机上有人改了偏好。 */
function changeOnHost({ fake }: TestStore, values: Record<string, string | number>): void {
  const { preferences } = fake.core().snapshot;
  fake.core().push({
    type: "preferencesChanged",
    data: { revision: preferences.revision + 1, values: { ...preferences.values, ...values } },
  });
}

describe("壁纸取色", () => {
  test("跟随壁纸只影响本机显示的颜色，用户选的颜色不变，也不推给主机", async () => {
    const store = storeOn();
    await store.session.start();
    const color = signal<string | null>("#336699");
    const appearance = new Appearance(store.session, store.prefs, color);
    appearance.setAccent(presetAccent("orange"));
    await store.settings.flush();
    const sent = store.fake.argsOf("agent.preferences.patch").length;

    expect(appearance.shownAccent().scheme).toBe("orange");
    expect(await appearance.followWallpaper(true)).toBe(true);
    expect(appearance.shownAccent()).toEqual(customAccent(0x336699));
    color.set("#99CCFF");
    expect(appearance.shownAccent().rgb).toBe(0x99ccff);
    expect(appearance.accent().scheme).toBe("orange");
    await store.settings.flush();
    expect(store.fake.argsOf("agent.preferences.patch").length).toBe(sent);
  });

  test("系统给不出壁纸色时用用户选的颜色", async () => {
    const store = storeOn();
    const appearance = new Appearance(store.session, store.prefs, () => null);
    await appearance.followWallpaper(true);
    expect([appearance.wallpaper(), appearance.shownAccent()]).toEqual([null, appearance.accent()]);
  });
});

describe("外观同步", () => {
  test("以主机的取值为准，存进本机", async () => {
    const store = storeOn();
    await store.session.start();
    changeOnHost(store, { [MODE]: "dark", [SCHEME]: "custom", [CUSTOM]: 0xff123456 });
    expect(store.appearance.colorScheme()).toBe("dark");
    expect(store.appearance.accent()).toEqual(customAccent(0x123456));
    await settle();
    expect(store.prefs.get(MODE, "")).toBe("dark");
  });

  test("改自定义色时两个键一起写，界面不闪回旧色", async () => {
    const store = storeOn();
    await store.session.start();
    changeOnHost(store, { [SCHEME]: "custom", [CUSTOM]: 0xff111111 });
    store.appearance.setAccent(customAccent(0xabcdef));
    expect(store.appearance.accent().rgb).toBe(0xabcdef);
    await store.settings.flush();
    expect(store.appearance.accent().rgb).toBe(0xabcdef);
    expect(store.fake.argsOf("agent.preferences.patch")).toEqual([
      { values: { [SCHEME]: "custom", [CUSTOM]: 0xffabcdef } },
    ]);
  });

  test("主机没有接受时恢复成主机的取值", async () => {
    const store = storeOn();
    await store.session.start();
    changeOnHost(store, { [MODE]: "light" });
    store.fake.fail(PATCH, refused);
    store.appearance.setColorScheme("dark");
    expect(store.appearance.colorScheme()).toBe("dark");
    await store.settings.flush();
    await settle();
    expect(store.appearance.colorScheme()).toBe("light");
  });

  test("主机从没存过、又一直拒绝：只发一次，退回原来的样子，留下原因", () =>
    withClock(async (clock) => {
      const { appearance, fake, session, settings } = storeOn();
      await session.start();
      fake.fail(PATCH, refused, Infinity);
      appearance.setColorScheme("dark");
      appearance.setAccent(presetAccent("green"));
      await clock.advance(3000);
      expect(fake.argsOf(PATCH)).toHaveLength(1);
      expect([appearance.colorScheme(), appearance.accent().scheme]).toEqual(["system", "blue"]);
      expect([settings.error(MODE)?.message, settings.error(SCHEME)?.message]).toEqual(["disk full", "disk full"]);

      fake.heal(PATCH);
      appearance.setColorScheme("dark");
      await clock.advance(3000);
      expect(fake.core().snapshot.preferences.values[MODE]).toBe("dark");
      expect(settings.error(MODE)).toBeNull();
    }));

  test("只存在本机的旧外观被拒绝：本机保持原样，每次连上只补一次", () =>
    withClock(async (clock) => {
      const { appearance, fake, session } = storeOn({ params: { prefs: { [MODE]: "dark" } } });
      fake.fail(PATCH, refused, Infinity);
      await session.start();
      await clock.advance(3000);
      expect(fake.argsOf(PATCH)).toHaveLength(1);
      fake.core().disconnect();
      fake.core().reconnect();
      await clock.advance(3000);
      expect(fake.argsOf(PATCH)).toHaveLength(2);
      expect(appearance.colorScheme()).toBe("dark");
    }));

  test("发出后断线：保留改动，重连后补发", async () => {
    const store = storeOn();
    const { appearance, fake, session, settings } = store;
    await session.start();
    changeOnHost(store, { [MODE]: "light" });
    fake.fail(PATCH, lost);
    appearance.setColorScheme("dark");
    await settings.flush();
    await settle();
    expect(appearance.colorScheme()).toBe("dark");

    fake.core().disconnect();
    fake.core().reconnect();
    await settings.flush();
    await settle();
    expect(appearance.colorScheme()).toBe("dark");
    expect(fake.core().snapshot.preferences.values[MODE]).toBe("dark");
    expect(settings.error(MODE)).toBeNull();
  });

  test("没等到答复但主机其实存好了：之后别处再改，以主机为准", async () => {
    const store = storeOn();
    const { appearance, fake, session, settings } = store;
    await session.start();
    changeOnHost(store, { [MODE]: "light" });
    fake.core().respond(PATCH, () => {
      changeOnHost(store, { [MODE]: "dark" });
      throw lost;
    });
    appearance.setColorScheme("dark");
    await settings.flush();
    await settle();
    changeOnHost(store, { [MODE]: "light" });
    expect(appearance.colorScheme()).toBe("light");
    fake.core().reconnect();
    await settings.flush();
    expect(fake.argsOf(PATCH)).toHaveLength(1);
  });

  test("断线时改的，重连后主机没变过才推上去", async () => {
    const store = storeOn();
    await store.session.start();
    changeOnHost(store, { [MODE]: "light" });
    store.fake.core().disconnect();
    store.appearance.setColorScheme("dark");
    store.fake.core().reconnect();
    expect(store.appearance.colorScheme()).toBe("dark");
    await store.settings.flush();
    expect(store.fake.core().snapshot.preferences.values[MODE]).toBe("dark");

    store.fake.core().disconnect();
    store.appearance.setColorScheme("light");
    const { snapshot } = store.fake.core();
    store.fake.core().replace({
      ...snapshot,
      preferences: { ...snapshot.preferences, values: { ...snapshot.preferences.values, [MODE]: "system" } },
    });
    expect(store.appearance.colorScheme()).toBe("system");
  });

  test("旧版本只存在本机的外观补给内嵌主机", async () => {
    const store = storeOn({ params: { prefs: { [MODE]: "dark", [SCHEME]: "custom", [CUSTOM]: 0xff654321 | 0 } } });
    const core = store.fake.core();
    core.replace({ ...core.snapshot, preferences: { revision: 1, values: {} } });
    await store.session.start();
    expect(store.appearance.colorScheme()).toBe("dark");
    expect(store.appearance.accent().rgb).toBe(0x654321);
    await store.settings.flush();
    const { values } = core.snapshot.preferences;
    expect([values[MODE], values[SCHEME], values[CUSTOM]]).toEqual(["dark", "custom", 0xff654321]);
  });

  test("换回预设时保留调过的自定义色", async () => {
    const store = storeOn({ params: { prefs: { [SCHEME]: "custom", [CUSTOM]: 0xff654321 | 0 } } });
    store.appearance.setAccent(presetAccent("orange"));
    expect(store.appearance.accent().scheme).toBe("orange");
    expect(store.prefs.get(CUSTOM, 0) & 0xffffff).toBe(0x654321);
  });
});

describe("本机偏好", () => {
  test("存不进去时恢复原值；`save` 交给调用处说明，`set` 统一提示", async () => {
    const { fake, prefs } = storeOn();
    saveFailure.set(null);
    fake.fail("prefs.set", new BridgeError("ioError", "disk full"));
    const saving = prefs.save("mobile.test", true);
    expect(prefs.get("mobile.test", false)).toBe(true);
    expect(await saving).toBe(false);
    expect([prefs.get("mobile.test", false), saveFailure()]).toEqual([false, null]);

    expect(await prefs.save("mobile.test", true)).toBe(true);
    expect(prefs.get("mobile.test", false)).toBe(true);

    fake.fail("prefs.set", new BridgeError("ioError", "disk full"));
    await prefs.set("mobile.test", false);
    expect(prefs.get("mobile.test", false)).toBe(true);
    expect(saveFailure()?.message).toBe("disk full");
    saveFailure.set(null);
  });
});

describe("草稿与最近搜索", () => {
  test("草稿停止改动后保存，退到后台时立即保存", () =>
    withClock(async (clock) => {
      const store = storeOn();
      store.drafts.write("newtask", { text: "a" });
      store.drafts.write("newtask", { text: "ab" });
      expect(store.drafts.read("newtask")).toEqual({ text: "ab" });
      expect(store.fake.argsOf("prefs.set")).toEqual([]);
      await clock.advance(500);
      expect(store.fake.argsOf<unknown>("prefs.set").length).toBe(1);
      expect(store.drafts.read("newtask")).toEqual({ text: "ab" });

      store.drafts.write("newtask", null);
      store.fake.emit("lifecycle", { visible: false });
      await settle();
      expect(store.fake.argsOf<unknown>("prefs.set").length).toBe(2);
      expect(store.drafts.read("newtask")).toBe(null);
    }));

  test("最近搜索去重，最多十条，新的在前", () => {
    const { recentSearches } = storeOn();
    for (let index = 0; index < 11; index += 1) recentSearches.add(`q${index}`);
    recentSearches.add(" q5 ");
    recentSearches.add("  ");
    expect(recentSearches.list()).toEqual(["q5", "q10", "q9", "q8", "q7", "q6", "q4", "q3", "q2", "q1"]);
    recentSearches.remove("q10");
    expect(recentSearches.list().length).toBe(9);
    recentSearches.clear();
    expect(recentSearches.list()).toEqual([]);
  });
});
