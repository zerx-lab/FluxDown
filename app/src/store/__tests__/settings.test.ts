import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../bridge";
import { settle, storeOn, withClock } from "./harness";

const KEY = "default_save_dir";
const conflict = (): BridgeError => new BridgeError("conflict", "config revision conflict", { retryable: true });

describe("设置写入", () => {
  test("先生效，停止改动 250 毫秒后合并成一次请求", () =>
    withClock(async (clock) => {
      const { fake, session, settings } = storeOn();
      await session.start();
      const { revision } = fake.core().snapshot.daemon.config;
      void settings.set(KEY, "/a");
      const saved = [settings.set(KEY, "/b"), settings.set("log_max_size_mb", 20)];
      expect(settings.text(KEY)).toBe("/b");
      await clock.advance(249);
      expect(fake.argsOf("daemon.config.patch")).toEqual([]);
      await clock.advance(1);
      expect(await Promise.all(saved)).toEqual([true, true]);
      expect(fake.argsOf("daemon.config.patch")).toEqual([
        { expectedRevision: revision, values: { [KEY]: "/b", log_max_size_mb: "20" } },
      ]);
      expect(settings.number("log_max_size_mb")).toBe(20);
    }));

  test("云同步的键走偏好通道，用同步键名", async () => {
    const { fake, session, settings } = storeOn();
    await session.start();
    void settings.set("max_concurrent_tasks", 3);
    await settings.flush();
    expect(fake.argsOf("daemon.config.patch")).toEqual([]);
    expect(fake.argsOf("agent.preferences.patch")).toEqual([{ values: { "download.max_concurrent_tasks": 3 } }]);
  });

  test("修订冲突取新值重放，最多三次", async () => {
    const { fake, session, settings } = storeOn();
    await session.start();
    fake.fail("daemon.config.patch", conflict(), 3);
    const saved = settings.set(KEY, "/new");
    await settings.flush();
    expect(await saved).toBe(true);
    expect(settings.text(KEY)).toBe("/new");
    expect(fake.argsOf<unknown>("daemon.config.patch").length).toBe(4);
    expect(fake.argsOf<unknown>("daemon.config.get").length).toBe(3);
  });

  test("仍然冲突就恢复原值并留下原因，再改时清除", async () => {
    const { fake, session, settings } = storeOn();
    await session.start();
    const original = settings.text(KEY);
    fake.fail("daemon.config.patch", conflict(), 4);
    const saved = settings.set(KEY, "/new");
    await settings.flush();
    expect(await saved).toBe(false);
    expect(settings.text(KEY)).toBe(original);
    expect(settings.error(KEY) === null).toBe(false);

    const again = settings.set(KEY, "/again");
    expect(settings.error(KEY)).toBe(null);
    await settings.flush();
    expect(await again).toBe(true);
  });

  test("只读时不改值也不发请求", async () => {
    const { fake, session, settings } = storeOn();
    await session.start();
    const original = settings.text(KEY);
    fake.core().disconnect();
    expect(await settings.set(KEY, "/new")).toBe(false);
    expect(settings.text(KEY)).toBe(original);
    expect(settings.error(KEY) === null).toBe(false);
    expect(fake.argsOf("daemon.config.patch")).toEqual([]);
  });

  test("切换主机前发出还在等待的改动，写到原主机", async () => {
    const { fake, session, settings } = storeOn();
    await session.start();
    void settings.set(KEY, "/pending");
    await session.switchTo("nas");
    await settle();
    expect(fake.core("local").snapshot.daemon.config.values[KEY]).toBe("/pending");
    expect(settings.text(KEY)).toBe("/volume1/downloads");
  });
});
