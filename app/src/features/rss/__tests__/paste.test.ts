// 共用的粘贴按钮，借「添加订阅源」的地址框测试。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import type { FakeHost } from "../../../bridge/fake/host";
import { type Opened, openRss } from "./harness";

const URL_FIELD = "id:rss-new-url";
const FEED = "https://n.example/feed";
const EMPTY = "剪贴板";

async function openAdd(platform: "ios" | "android", clipboard: string | null, before?: (fake: FakeHost) => void): Promise<Opened> {
  const opened = await openRss({ sources: [], items: [], before, screen: { platform } });
  if (clipboard !== null) await opened.fake.handlers["clipboard.write"]!({ text: clipboard });
  await opened.app.press("添加源");
  await opened.app.waitFor(URL_FIELD);
  return opened;
}

describe("Android", () => {
  test("读剪贴板填进输入框", async () => {
    const { app } = await openAdd("android", ` ${FEED}\n`);
    await app.press("id:paste");
    await app.waitUntil(() => app.value(URL_FIELD) === FEED);
  });

  test("没有文字时写在说明行并播报，内容一变就消失", async () => {
    const { app, says, until } = await openAdd("android", null);
    await app.press("id:paste");
    await until(EMPTY);
    expect(says("支持 RSS")).toBe(false);
    await app.type(URL_FIELD, "h");
    expect(says(EMPTY)).toBe(false);
    expect(says("支持 RSS")).toBe(true);
  });

  test("读取失败写明原因", async () => {
    const { app, until } = await openAdd("android", FEED, (fake) =>
      fake.fail("clipboard.read", new BridgeError("unavailable", "denied", undefined, "系统拒绝了读取")),
    );
    await app.press("id:paste");
    await until("系统拒绝了读取");
  });

  test("读到一半用户自己输入了，读到的作废", async () => {
    const { app, fake } = await openAdd("android", FEED);
    const release = fake.hold("clipboard.read");
    await app.press("id:paste");
    await app.type(URL_FIELD, "mine");
    release();
    await app.wait(100);
    expect(app.value(URL_FIELD)).toBe("mine");
  });
});

describe("iOS", () => {
  test("用系统按钮，不由程序读剪贴板", async () => {
    const { app, fake } = await openAdd("ios", "别的内容");
    const button = app.nativeProps("id:paste");
    expect(button?.name).toBe("fluxdown.paste");
    expect(button?.props).toMatchObject({ display: "icon" });
    expect(app.layout("id:paste")!.height).toBeGreaterThanOrEqual(44);
    await app.nativeEvent("id:paste", "paste", { text: FEED });
    expect(app.value(URL_FIELD)).toBe(FEED);
    expect(fake.argsOf("clipboard.read")).toEqual([]);
  });

  test("读到一半用户自己输入了，读到的作废", async () => {
    const { app } = await openAdd("ios", null);
    await app.nativeEvent("id:paste", "reading", {});
    await app.type(URL_FIELD, "https://typed.example/rss");
    await app.nativeEvent("id:paste", "paste", { text: FEED });
    expect(app.value(URL_FIELD)).toBe("https://typed.example/rss");
    await app.nativeEvent("id:paste", "reading", {});
    await app.nativeEvent("id:paste", "paste", { text: FEED });
    await app.waitUntil(() => app.value(URL_FIELD) === FEED);
  });

  test("没有文字时同样写在说明行", async () => {
    const { app, until } = await openAdd("ios", null);
    await app.nativeEvent("id:paste", "paste", { text: null });
    await until(EMPTY);
  });
});
