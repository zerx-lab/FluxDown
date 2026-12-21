import { afterEach, expect, mock, test, vi } from "bun:test";
import { createStorageArea } from "@/utils/storage-mock.test-util";
import type { BrowserDownloadNotice } from "./protocol";

// 每个进程只启动一次后台，隔离 Bun 的全局模块替换与长期注册的浏览器监听器。
const mode = process.env.FLUXDOWN_TEST_DOWNLOAD_UI;
if (!mode) {
  test.each(["modern", "legacy", "unsupported", "no-downloads"])("browser download UI (%s)", async (mode) => {
    const child = Bun.spawn([process.execPath, "test", import.meta.path], {
      env: { ...process.env, FLUXDOWN_TEST_DOWNLOAD_UI: mode }, stdout: "ignore", stderr: "pipe",
    });
    const output = await new Response(child.stderr).text();
    if (await child.exited) throw new Error(output);
  });
} else {
  const sync = createStorageArea();
  const storageListener = mock();
  const created = mock();
  const changed = mock();
  const setUiOptions = mock(async (_options: { enabled: boolean }) => {});
  const setShelfEnabled = mock((_enabled: boolean) => {});
  const page = mock(async (_tabId: number, _notice: BrowserDownloadNotice, _options: { frameId: number }) => ({ ok: true }));
  const system = mock(async (id: string, _options: { title: string; message: string }) => id);
  const clear = mock(async (_id: string) => true);
  const item = { id: 1, filename: "/custom/report.zip", state: "in_progress", exists: true };
  const search = mock(async () => [item]);
  const owned = new Set<number>();
  const downloads = {
    onCreated: { addListener: created }, onChanged: { addListener: changed }, search,
    setUiOptions: mode === "modern" ? setUiOptions : undefined,
    setShelfEnabled: mode === "modern" || mode === "legacy" ? setShelfEnabled : undefined,
  };
  const session = createStorageArea();
  mock.module("wxt/browser", () => ({ browser: {
    storage: { sync, local: createStorageArea(), session, onChanged: { addListener: storageListener } },
    downloads: mode === "no-downloads" ? undefined : downloads,
    tabs: { query: async (query: { active?: boolean }) => query.active ? [{ id: 42 }] : [{ id: 42 }, { id: 99 }], sendMessage: page },
    notifications: { create: system, clear, onClicked: { addListener: () => {} } },
  } }));
  mock.module("./browser-handoff", () => ({
    isHandoffOwnedDownload: (id: number) => owned.has(id),
  }));
  // WXT 在模块初始化时读取浏览器能力，需先安装对应平台的 mock。
  const { installSettingsCacheListener } = await import("./settings-cache");
  const { installBrowserDownloadUi } = await import("./browser-downloads");
  const { downloadUiApi } = await import("@/utils/platform");
  installSettingsCacheListener();
  function drain() {
    const { promise, resolve } = Promise.withResolvers<void>();
    setImmediate(resolve);
    return promise;
  }
  async function change(enabled: boolean, keepBrowserDownloadUi: boolean) {
    sync.data.settings = { enabled, keepBrowserDownloadUi };
    storageListener.mock.calls[0][0]({ settings: { newValue: sync.data.settings } }, "sync");
    await drain();
  }

  if (mode === "unsupported" || mode === "no-downloads") {
    test("native-only browsers do not install replacement notices", async () => {
      installBrowserDownloadUi();
      await change(true, false);
      expect(downloadUiApi()).toBeUndefined();
      expect(created).not.toHaveBeenCalled();
      expect(changed).not.toHaveBeenCalled();
    });
  } else {
    installBrowserDownloadUi();
    await drain();
    const visibility = () => mode === "modern"
      ? setUiOptions.mock.calls.map(([options]) => options.enabled)
      : setShelfEnabled.mock.calls.map(([enabled]) => enabled);
    const startup = visibility();
    afterEach(() => vi.useRealTimers());

    test("existing settings hide by default; interception follows changes without overwriting the UI choice", async () => {
      expect(startup).toEqual([false]);
      setUiOptions.mockClear();
      setShelfEnabled.mockClear();
      await change(true, true);
      await change(false, true);
      await change(true, true);
      await change(true, false);
      await change(false, false);
      await change(true, false);
      expect(visibility()).toEqual([true, true, true, false, true, false]);
      if (mode === "modern") expect(setShelfEnabled).not.toHaveBeenCalled();
    });

    test("a delayed settings read cannot hide the UI after the user restored it", async () => {
      const stale = Promise.withResolvers<Record<string, unknown>>();
      const get = sync.get;
      sync.get = () => stale.promise;
      await change(true, false);
      sync.get = get;
      await change(true, true);
      stale.resolve({ settings: { enabled: true, keepBrowserDownloadUi: false } });
      await drain();
      expect(visibility().at(-1)).toBe(true);
    });

    async function start(keep: boolean) {
      await change(true, keep);
      page.mockClear();
      system.mockClear();
      clear.mockClear();
      vi.useFakeTimers();
      item.id++;
      item.state = "in_progress";
      created.mock.calls[0][0](item);
      await Promise.resolve();
      await Promise.resolve();
      vi.advanceTimersByTime(501);
      vi.useRealTimers();
      await drain();
    }
    async function finish() {
      item.state = "complete";
      changed.mock.calls[0][0]({ id: item.id, state: { current: item.state } });
      await drain();
    }
    const phases = () => page.mock.calls.map(([, notice]) => notice.phase);

    test("only hidden UI receives replacement start and completion notices", async () => {
      await start(false);
      await finish();
      expect(phases()).toEqual(["started", "done"]);
      await start(true);
      await finish();
      expect(phases()).toEqual([]);
      expect(system).not.toHaveBeenCalled();
    });

    test("a rejected request to hide native UI does not trigger duplicate notices", async () => {
      const denied = new Error("Download UI access denied");
      if (mode === "modern") setUiOptions.mockRejectedValueOnce(denied);
      else setShelfEnabled.mockImplementationOnce(() => { throw denied; });
      await start(false);
      await finish();
      expect(phases()).toEqual([]);
      expect(system).not.toHaveBeenCalled();
    });

    test("restoring the UI closes an in-flight start card without a duplicate completion", async () => {
      const received = Promise.withResolvers<{ ok: boolean }>();
      page.mockImplementationOnce(() => received.promise);
      await start(false);
      expect(phases()).toEqual(["started"]);
      await change(true, true);
      await finish();
      received.resolve({ ok: true });
      await drain();
      expect(phases()).toEqual(["started", "failed"]);
      expect(system).not.toHaveBeenCalled();
    });

    test("disabling interception retires the system start notice instead of sending a completion", async () => {
      page.mockResolvedValueOnce({ ok: false });
      await start(false);
      await change(false, false);
      await finish();
      expect(system).toHaveBeenCalledTimes(1);
      expect(clear.mock.calls).toEqual([[system.mock.calls[0][0]]]);
    });

    test.each(["restored", "handoff"])("a pending page rejection does not notify after %s", async (cause) => {
      const received = Promise.withResolvers<{ ok: boolean }>();
      page.mockImplementationOnce(() => received.promise);
      await start(false);
      expect(phases()).toEqual(["started"]);
      if (cause === "restored") await change(true, true);
      else owned.add(item.id);
      received.resolve({ ok: false });
      await drain();
      expect(system).not.toHaveBeenCalled();
      await finish();
      expect(phases()).toEqual(["started"]);
      expect(system).not.toHaveBeenCalled();
      owned.delete(item.id);
    });

    test("a delayed completion rejection closes the start card after restoring the UI", async () => {
      await start(false);
      const received = Promise.withResolvers<{ ok: boolean }>();
      page.mockImplementationOnce(() => received.promise);
      await finish();
      expect(phases()).toEqual(["started", "done"]);
      await change(true, true);
      received.resolve({ ok: false });
      await drain();
      expect(phases()).toEqual(["started", "done", "failed"]);
      expect(system).not.toHaveBeenCalled();
    });

    test.each(["page", "system"])("completion search failure retires the %s start notice", async (channel) => {
      if (channel === "system") page.mockResolvedValueOnce({ ok: false });
      await start(false);
      const key = `fluxdown-browser-download-started:${item.id}`;
      expect(session.data[key]).toEqual({ channel, tabId: 42 });
      search.mockRejectedValueOnce(new Error("search denied"));
      await finish();
      expect(session.data[key]).toBeUndefined();
      if (channel === "page") {
        expect(phases()).toEqual(["started", "failed"]);
        expect(system).not.toHaveBeenCalled();
      } else {
        expect(phases()).toEqual(["started"]);
        expect(system).toHaveBeenCalledTimes(1);
        expect(clear.mock.calls).toEqual([[system.mock.calls[0][0]]]);
      }
    });

    async function resumeNotice(channel: "page" | "system", keepBrowserUi: boolean) {
      await change(true, keepBrowserUi);
      page.mockClear();
      system.mockClear();
      clear.mockClear();
      // 唤醒 SW 的终态事件不再有对应的 onCreated，且发起页已不是当前活动页。
      item.id++;
      const key = `fluxdown-browser-download-started:${item.id}`;
      await session.set({ [key]: { channel, tabId: 99 } });
      return key;
    }

    test.each(["complete", "interrupted"])("a terminal %s event after worker sleep closes only the original tab's card", async (state) => {
      const key = await resumeNotice("page", true);
      item.state = state;
      changed.mock.calls[0][0]({ id: item.id, state: { current: state } });
      await drain();
      expect(page.mock.calls).toEqual([[99, {
        action: "browserDownload", phase: "failed", downloadId: item.id, name: "",
      }, { frameId: 0 }]]);
      expect(session.data[key]).toBeUndefined();
      expect(clear).not.toHaveBeenCalled();
      expect(system).not.toHaveBeenCalled();
    });

    test("after worker sleep, hidden UI gets a completion on the original tab only", async () => {
      const key = await resumeNotice("page", false);
      await finish();
      expect(page.mock.calls.map(([tabId, notice]) => [tabId, notice.phase, notice.name])).toEqual([
        [99, "done", "report.zip"],
      ]);
      expect(session.data[key]).toBeUndefined();
      expect(clear).not.toHaveBeenCalled();
      expect(system).not.toHaveBeenCalled();
    });

    test.each([true, false])("after worker sleep, system notice is settled on the same channel (native UI: %s)", async (keepBrowserUi) => {
      const key = await resumeNotice("system", keepBrowserUi);
      await finish();
      expect(page).not.toHaveBeenCalled();
      if (keepBrowserUi) {
        expect(system).not.toHaveBeenCalled();
        expect(clear.mock.calls).toEqual([[`fluxdown-browser-download-${item.id}`]]);
      } else {
        expect(clear).not.toHaveBeenCalled();
        expect(system.mock.calls.map(([id]) => id)).toEqual([`fluxdown-browser-download-${item.id}`]);
      }
      expect(session.data[key]).toBeUndefined();
    });

    test("a refused restore directs the user to Downloads without repeatedly notifying", async () => {
      const denied = new Error("Another extension disabled the download UI");
      function rejectRestore() {
        if (mode === "modern") setUiOptions.mockRejectedValueOnce(denied);
        else setShelfEnabled.mockImplementationOnce(() => { throw denied; });
      }
      system.mockClear();
      rejectRestore();
      await change(true, true);
      expect(system).toHaveBeenCalledTimes(1);
      expect(system.mock.calls[0][1].message).toMatch(/Downloads|下载内容/);
      rejectRestore();
      await change(false, true);
      expect(system).toHaveBeenCalledTimes(1);
    });
  }
}
