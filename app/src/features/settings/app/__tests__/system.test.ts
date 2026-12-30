import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import type { Shell } from "../../../../shell/__tests__/harness";
import { available, IOS, last, openSettings, visitSystemSettings } from "./harness";

/** 设置标签上有没有圆点；读屏读出「有新内容」。 */
const dotted = ({ app }: Shell): boolean => app.shows("role:tab[/^设置, /]");

describe("应用更新", () => {
  test("有新版本时标签上有圆点；跳过后圆点消失，仍可更新", async () => {
    let status = available({ phase: "idle", hasUpdate: false, latestVersion: "" });
    const shell = await openSettings({
      page: "update",
      before: (host) => {
        host.handlers["update.status"] = () => Promise.resolve(status);
      },
    });
    const { app, fake, until } = shell;
    expect(dotted(shell)).toBe(false);
    status = available();
    fake.emit("update.changed", status);
    await until("可更新到 v0.9.1");
    await app.back();
    await app.back();
    await app.waitUntil(() => dotted(shell));

    await app.press("id:settings-about");
    await app.press("id:settings-update");
    await app.press("跳过此版本");
    await app.waitUntil(() => fake.argsOf("update.skip").length === 1);
    expect(last(shell, "update.skip")).toEqual({ version: "0.9.1" });
    await fake.handlers["prefs.set"]({ values: { "mobile.update_skipped_version": "0.9.1" } });
    fake.emit("update.changed", available());
    await until("你跳过了这个版本");
    expect(app.shows("跳过此版本")).toBe(false);
    expect(app.shows("下载更新 (64.0\u00a0MB)")).toBe(true);
    await app.back();
    await app.back();
    await app.waitUntil(() => !dotted(shell));
  });

  test("计量网络上先确认再下载；下载时显示进度并能取消", async () => {
    const { app, fake, until, says } = await openSettings({ page: "update" });
    fake.emit("update.changed", available());
    await app.setNetworkState({ kind: "cellular", expensive: true });
    app.onDialog(() => "取消");
    await app.press("下载更新 (64.0\u00a0MB)");
    await app.waitUntil(() => app.dialogs().length === 1);
    expect(fake.argsOf("update.download")).toHaveLength(0);

    app.onDialog(() => "下载更新 (64.0\u00a0MB)");
    await app.press("下载更新 (64.0\u00a0MB)");
    await app.waitUntil(() => fake.argsOf("update.download").length === 1);
    fake.emit("update.changed", available({ phase: "downloading", downloadedBytes: 16 * 1024 * 1024 }));
    await until("16.0\u00a0MB / 64.0\u00a0MB");
    expect(says("跳过此版本")).toBe(false);
    await app.press("取消");
    await app.waitUntil(() => fake.argsOf("update.cancel").length === 1);
  });

  test("有任务在下载时先说明会中断；安装程序关闭后给出两个动作", async () => {
    const shell = await openSettings({ page: "update" });
    const { app, fake, until } = shell;
    fake.emit("update.changed", available({ phase: "ready" }));
    app.onDialog(() => "安装更新");
    await app.press("安装更新");
    await app.waitUntil(() => fake.argsOf("update.install").length === 2);
    expect(app.dialogs()[0]?.message).toContain("2 个下载将被中断");
    expect(last(shell, "update.install")).toEqual({ chooser: false, confirmed: true });

    fake.emit("update.changed", available({ phase: "installing", installPending: true, installerClosed: true }));
    await until("更新可能没有装好");
    await app.press("重新安装");
    await app.waitUntil(() => fake.argsOf("update.install").length === 4);
    await app.press("换用其他安装程序");
    await app.waitUntil(() => fake.argsOf("update.install").length === 6);
    expect(last(shell, "update.install")).toEqual({ chooser: true, confirmed: true });
  });

  test("下载失败写明原因、能重试，原始错误收在详情里", async () => {
    const { app, fake, until, says } = await openSettings({ page: "update" });
    fake.emit("update.changed", available({ phase: "failed", failure: "network", errorDetail: "tls handshake eof" }));
    await until("上次更新失败");
    expect(says("tls handshake eof")).toBe(false);
    await app.press("重试");
    await app.waitUntil(() => fake.argsOf("update.download").length === 1);
  });

  test("关掉自动检查后，「仅 Wi-Fi」不能点", async () => {
    const { app } = await openSettings({ page: "update" });
    await app.press("id:mobile.update_auto_check");
    await app.waitUntil(() => app.accessibility("id:mobile.update_wifi_only")?.disabled === true);
  });

  test("商店版只写明去哪里更新，不发出任何更新调用", async () => {
    const { app, fake, until } = await openSettings({ page: "update", params: { ...IOS, flavor: "store" } });
    await until("新版本在 App Store 中更新");
    expect(app.shows("检查更新")).toBe(false);
    expect(fake.calls.filter(({ name }) => name.startsWith("update."))).toEqual([]);
  });
});

const HEALTHY = { model: "Pixel 10", os: "16", sdk: "36", engine: "live", network: "wifi", networkValidated: "true" };

function collecting(shell: { fake: Shell["fake"] }, device: Record<string, string>): void {
  shell.fake.handlers["diagnostics.collect"] = () => {
    shell.fake.calls.push({ name: "diagnostics.collect", args: null });
    return Promise.resolve({ device, report: "FluxDown report" });
  };
}

describe("诊断", () => {
  test("问题排在前面，点按去能解决的地方，回来自动重新检查", async () => {
    const shell = await openSettings({
      page: "doctor",
      before: (fake) => collecting({ fake }, { ...HEALTHY, notifications: "disabled", linkMagnet: "com.other.app" }),
    });
    const { app, fake, until, says } = shell;
    await until("需要处理（2）");
    expect(says("com.other.app")).toBe(true);
    await app.press("id:check-notifications-0");
    await app.waitUntil(() => fake.argsOf("system.openSettings").length === 1);
    expect(last(shell, "system.openSettings")).toEqual({ page: "notifications" });
    await app.press("id:check-links-0");
    await app.waitUntil(() => fake.argsOf("system.openSettings").length === 2);
    expect(last(shell, "system.openSettings")).toEqual({ page: "defaultLinks" });

    const before = fake.argsOf("diagnostics.collect").length;
    await visitSystemSettings(shell);
    await app.waitUntil(() => fake.argsOf("diagnostics.collect").length > before);
  });

  test("没有问题时说一切正常；不认识的键不显示", async () => {
    const { until, says } = await openSettings({
      page: "doctor",
      before: (fake) => collecting({ fake }, { ...HEALTHY, brandNewKey: "secret-value" }),
    });
    await until("一切正常");
    expect(says("需要处理")).toBe(false);
    expect(says("secret-value")).toBe(false);
  });

  test("存储写不进去时带去存储设置；连着别的主机时不跳到那台的存储", async () => {
    const broken = { ...HEALTHY, storageWritable: "false" };
    const here = await openSettings({ page: "doctor", before: (fake) => collecting({ fake }, broken) });
    await here.app.press("id:check-storage-0");
    await here.app.waitFor("id:check-storage-0", { state: "gone" });

    const nas = await openSettings({ page: "doctor", hostId: "nas", before: (fake) => collecting({ fake }, broken) });
    await nas.until("无法写入下载文件夹");
    expect(nas.app.accessibility("id:check-storage-0")?.role).not.toBe("button");
  });

  test("下载服务打不开时仍能导出日志", async () => {
    const shell = await openSettings({
      page: "doctor",
      before: (fake) => {
        fake.fail("session.open", new BridgeError("unavailable", "engine did not start"), Infinity);
        collecting({ fake }, { ...HEALTHY, engine: "failed:unavailable" });
      },
    });
    const { app, fake, until } = shell;
    await until("没能启动（unavailable）");
    await app.press("id:report-logs");
    await app.waitUntil(() => fake.argsOf("diagnostics.exportLogs").length === 1);
    expect(last(shell, "diagnostics.exportLogs")).toEqual({ sessionId: null });
  });

  test("共享日志：选错文件夹、写不进去与授权之后各说各的", async () => {
    const FOLDER = "Documents/FluxDown/Logs";
    const { app, fake, until, says } = await openSettings({
      page: "doctor",
      before: (host) => {
        host.handlers["diagnostics.sharedLogs"] = () => Promise.resolve({ state: "unavailable", folder: FOLDER });
      },
    });
    await until("无法写入共享日志文件夹");
    fake.fail("diagnostics.pickSharedLogs", new BridgeError("invalidArgument", "wrong tree", undefined, `请直接使用打开时显示的 ${FOLDER}`));
    await app.press("id:shared-logs");
    await until(`请直接使用打开时显示的 ${FOLDER}`);
    await app.press("id:shared-logs");
    await app.waitUntil(() => app.accessibility("id:shared-logs")?.role !== "button");
    expect(says("无法写入共享日志文件夹")).toBe(false);
  });

  test("iOS 关了「离开应用后继续」时，带去打开它", async () => {
    const { app, until } = await openSettings({
      page: "doctor",
      params: { ...IOS, prefs: { "mobile.bg_continue": false } },
      before: (fake) => collecting({ fake }, { model: "iPhone", os: "26.1", engine: "live", backgroundRefresh: "enabled" }),
    });
    await until("离开 App 时继续下载：关");
    expect(app.shows("id:shared-logs")).toBe(false);
    await app.press("id:check-background-0");
    await app.waitFor("id:mobile.bg_continue");
  });
});
