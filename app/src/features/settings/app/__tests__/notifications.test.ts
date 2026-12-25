import { describe, expect, test } from "nsh/test";
import type { BackgroundStatus, PermissionState } from "../../../../bridge";
import { BridgeError } from "../../../../bridge";
import type { FakeHost } from "../../../../bridge/fake/host";
import { IOS, last, openSettings, savedPrefs, visitSystemSettings } from "./harness";

const COMPLETE = "id:setting-download.notify_on_complete";
const SOUND_ONLY = "id:mobile.notify_complete_sound_only";
const BUTTONS = "id:mobile.notify_actions";
const FAILED = "id:mobile.notify_on_fail";

/** 按次给出权限答复，没有答复时维持原状；`set` 改成在系统设置里选的状态。 */
function permission(
  fake: FakeHost,
  start: PermissionState,
  answers: (PermissionState | Promise<PermissionState>)[] = [],
) {
  let state = start;
  fake.handlers["permission.status"] = () => Promise.resolve({ state });
  fake.handlers["permission.request"] = async (args) => {
    fake.calls.push({ name: "permission.request", args });
    state = (await answers.shift()) ?? state;
    return { state };
  };
  return {
    set: (next: PermissionState) => {
      state = next;
    },
  };
}

const background = (fake: FakeHost, status: Partial<BackgroundStatus>) => {
  fake.handlers["system.background"] = () =>
    Promise.resolve({ continuedProcessing: false, promoted: "on", restricted: false, ...status });
};

describe("通知权限", () => {
  test("被拒一次还能再问，被拒两次改去系统设置；回来就是新状态", async () => {
    // NSH 的类型库没有 `Promise.withResolvers`。
    let answer: (state: PermissionState) => void = () => {};
    const second = new Promise<PermissionState>((resolve) => {
      answer = resolve;
    });
    let system: ReturnType<typeof permission> | undefined;
    const shell = await openSettings({
      page: "notifications",
      screen: { clock: {} },
      before: (fake) => {
        system = permission(fake, "undetermined", ["denied", second]);
      },
    });
    const { app, fake, until, says } = shell;
    await app.press("允许通知");
    await until("通知已被关闭");
    expect(says("打开系统设置")).toBe(false);

    await app.press("允许通知");
    // 用户看过系统的询问再作答。
    await app.clock?.runFor(1_000);
    answer("denied");
    await until("打开系统设置");
    expect(fake.argsOf("permission.request")).toHaveLength(2);
    expect(fake.argsOf("system.openSettings")).toHaveLength(0);

    await app.press("打开系统设置");
    await app.waitUntil(() => fake.argsOf("system.openSettings").length === 1);
    expect(last(shell, "system.openSettings")).toEqual({ page: "notifications" });
    expect(fake.argsOf("permission.request")).toHaveLength(2);

    await visitSystemSettings(shell, () => system?.set("granted"));
    await until("通知已开启");
    expect(says("通知已被关闭")).toBe(false);
  });

  test("系统已经不再弹出询问时，直接带去系统设置", async () => {
    const shell = await openSettings({ page: "notifications", before: (fake) => void permission(fake, "denied") });
    await shell.app.press("允许通知");
    await shell.app.waitUntil(() => shell.fake.argsOf("system.openSettings").length === 1);
    expect(last(shell, "system.openSettings")).toEqual({ page: "notifications" });
  });

  test("iOS 只询问一次，被拒后就去系统设置", async () => {
    const shell = await openSettings({ page: "notifications", params: IOS, before: (fake) => void permission(fake, "denied") });
    await shell.until("打开系统设置");
    expect(shell.says("允许通知")).toBe(false);
  });

  test("测试通知没发出去时写明是哪一类被关了", async () => {
    const { app, until } = await openSettings({
      page: "notifications",
      before: (fake) => {
        permission(fake, "granted");
        fake.handlers["notify.test"] = () => Promise.resolve({ delivered: false });
      },
    });
    await app.press("id:notify-test");
    await until("「下载完成」这一类通知已在系统设置中关闭");
  });
});

describe("通知与后台", () => {
  test("两个平台各只有自己的项", async () => {
    const ANDROID_ONLY = [SOUND_ONLY, "id:mobile.notify_task_progress", "id:live-update", "id:battery"];
    const android = await openSettings({ page: "notifications" });
    for (const item of ANDROID_ONLY) expect(android.app.shows(item)).toBe(true);
    expect(android.app.shows("id:mobile.bg_continue")).toBe(false);

    const ios = await openSettings({ page: "notifications", params: IOS });
    for (const item of ANDROID_ONLY) expect(ios.app.shows(item)).toBe(false);
    expect(ios.app.shows("id:mobile.bg_continue")).toBe(true);
  });

  test("存不进去时恢复原值，并在这一行下面说明", async () => {
    const shell = await openSettings({ page: "notifications" });
    const { app, fake, says, until } = shell;
    fake.fail("prefs.set", new BridgeError("unavailable", "disk full"));
    await app.press(FAILED);
    await until("没有保存成功，已恢复原来的值");
    expect(app.accessibility(FAILED)?.checked).toBe("true");

    await app.press(FAILED);
    await app.waitUntil(() => app.accessibility(FAILED)?.checked === "false");
    expect(savedPrefs(shell)).toEqual({ "mobile.notify_on_fail": false });
    expect(says("没有保存成功")).toBe(false);
  });

  test("主机没有接受时恢复原值并说明，离开后不再提；重连期间不能改，写明原因", async () => {
    const { app, fake, says, until } = await openSettings({ page: "notifications", hostId: "nas" });
    fake.fail("agent.preferences.patch", new BridgeError("invalidArgument", "refused"));
    await app.press(COMPLETE);
    await until("这项内容没有被接受");
    expect(app.accessibility(COMPLETE)?.checked).toBe("true");
    await app.back();
    await app.press("id:settings-notifications");
    await app.waitFor(COMPLETE);
    expect(says("这项内容没有被接受")).toBe(false);

    fake.core("nas").disconnect();
    await until("与「书房 NAS」的连接断开了，正在重连");
    expect(app.accessibility(COMPLETE)?.disabled).toBe(true);
    expect(app.accessibility(FAILED)?.disabled).not.toBe(true);
  });

  test("不起作用的开关不能点，并写明先要打开什么", async () => {
    const { app, says, until } = await openSettings({ page: "notifications" });
    await app.press(SOUND_ONLY);
    await until("只响提示音的通知不带按钮");
    expect(app.accessibility(BUTTONS)?.disabled).toBe(true);
    await app.press(COMPLETE);
    await until("打开「完成通知」后可用");
    expect(app.accessibility(SOUND_ONLY)?.disabled).toBe(true);
    expect(says("只响提示音的通知不带按钮")).toBe(false);
  });

  test("实时更新：被系统关闭时去打开，系统太旧时只说明", async () => {
    const shell = await openSettings({ page: "notifications", before: (fake) => background(fake, { promoted: "off" }) });
    await shell.app.press("id:live-update");
    await shell.app.waitUntil(() => shell.fake.argsOf("system.openSettings").length === 1);
    expect(last(shell, "system.openSettings")).toEqual({ page: "promoted" });

    const old = await openSettings({ page: "notifications", before: (fake) => background(fake, { promoted: "unsupported" }) });
    await old.until("需要 Android 16 或更高版本");
  });

  test("iOS 关掉了后台刷新：给出 iOS 的说明，不提电池设置", async () => {
    const { app, until } = await openSettings({
      page: "notifications",
      params: IOS,
      before: (fake) => background(fake, { restricted: true }),
    });
    await until("后台 App 刷新：关");
    expect(app.shows("text:/不受限制/")).toBe(false);
  });
  test("电池限制：去系统里放开，回来显示不受限制；后台被禁止时给出入口", async () => {
    const shell = await openSettings({
      page: "notifications",
      before: (fake) => {
        permission(fake, "denied", ["granted"]);
        background(fake, { restricted: true });
      },
    });
    const { app, until } = shell;
    await app.press("id:battery");
    await until("不受限制");
    expect(last(shell, "permission.request")).toEqual({ name: "batteryUnrestricted" });
    await until("打开系统设置");
  });
});
