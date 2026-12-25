import { describe, expect, test } from "nsh/test";
import { BridgeError, type ExportItem } from "../../../../bridge";
import type { FakeHost } from "../../../../bridge/fake/host";
import type { Shell } from "../../../../shell/__tests__/harness";
import { IOS, last, linked, openSettings, savedPrefs } from "./harness";

const RULES = "download.capture_device_rules";
const SILENT = "id:setting-download.silent_download";

/** 当前主机的偏好里已有的规则，以及能选的两台设备。 */
function withRules(fake: FakeHost, rules: string): void {
  const core = fake.core();
  const { preferences } = core.snapshot;
  core.replace({
    ...core.snapshot,
    linkedDevices: [linked("aa11", "客厅电脑"), linked("bb22", "公司电脑")],
    preferences: { ...preferences, values: { ...preferences.values, [RULES]: rules } },
  });
}

const storedRules = ({ fake }: Shell) => fake.core().snapshot.preferences.values[RULES];

async function fillExtension({ app }: Shell, text: string): Promise<void> {
  await app.clear("id:capture-rule-extension");
  await app.type("id:capture-rule-extension", text);
}

describe("浏览器接管", () => {
  test("免打扰关着时两项附加选项不能点；打开后可以", async () => {
    const { app, fake, says } = await openSettings({ page: "browser" });
    const SKIP = "id:setting-download.silent_skip_selection";
    expect(app.accessibility(SKIP)?.disabled).toBe(true);
    expect(says("打开「免打扰下载」后可用")).toBe(true);
    await app.press(SILENT);
    await app.waitUntil(() => app.accessibility(SKIP)?.disabled !== true);
    await app.press(SKIP);
    await app.waitUntil(() => fake.core().snapshot.preferences.values["download.silent_skip_selection"] === true);
  });

  test("默认打开与磁贴只在安卓；没有加上磁贴时写出手动步骤", async () => {
    const shell = await openSettings({
      page: "browser",
      before: (fake) => {
        fake.handlers["tile.request"] = () => Promise.resolve({ result: "dismissed" });
      },
    });
    await shell.app.press("id:capture-tile");
    await shell.until("把「下载已复制的链接」拖进去");
    await shell.app.press("id:capture-default");
    await shell.app.waitUntil(() => shell.fake.argsOf("system.openSettings").length === 1);
    expect(last(shell, "system.openSettings")).toEqual({ page: "defaultLinks" });

    const ios = await openSettings({ page: "browser", params: IOS });
    for (const item of ["capture-tile", "capture-default", "mobile.clipboard_on_new"]) {
      expect(ios.app.shows(`id:${item}`)).toBe(false);
    }
    expect(ios.app.shows(SILENT)).toBe(true);
  });

  test("免打扰：连着别的主机时写明登录状态会直接发过去，在这部手机上不写", async () => {
    const nas = await openSettings({ page: "browser", hostId: "nas" });
    expect(nas.app.accessibility(SILENT)?.description).toContain("登录状态也会直接发到「书房 NAS」");
    const phone = await openSettings({ page: "browser" });
    expect(phone.app.accessibility(SILENT)?.description).not.toContain("登录状态");
  });

  test("从没连上过的主机：不拿默认值充数，连上后显示它存的", async () => {
    const shell = await openSettings({
      page: "browser",
      hostId: "nas",
      before: (fake) => {
        const core = fake.core("nas");
        core.replace({ ...core.snapshot, preferences: { revision: 2, values: { "download.silent_download": true } } });
        const refused = new BridgeError("unavailable", "connection refused", { retryable: true });
        fake.fail("session.open:nas", refused, Number.POSITIVE_INFINITY);
      },
    });
    const { app, fake, until } = shell;
    await until("还没有连上「书房 NAS」");
    expect(app.shows(SILENT)).toBe(false);
    expect(app.shows("id:capture-rule-pair")).toBe(false);

    fake.heal("session.open:nas");
    await app.back();
    await app.press("重试");
    await app.press("id:settings-browser");
    await app.waitUntil(() => app.accessibility(SILENT)?.checked === "true");
  });

  test("新建规则：写法统一；写错、重复或没选设备时说明，不发出请求", async () => {
    const shell = await openSettings({ page: "browser", before: (fake) => withRules(fake, "iso=link:bb22") });
    const { app, fake, until } = shell;
    await app.press("id:capture-rule-add");
    await app.waitFor("id:capture-rule-extension");
    await fillExtension(shell, "zip;exe");
    await app.press("id:editor-save");
    await until("请输入一个或多个扩展名");
    await until("请选择一台设备");

    await fillExtension(shell, "zip, ISO");
    await app.press("id:capture-rule-target-link:aa11");
    await app.press("id:editor-save");
    await until("「iso」已在另一条规则里");
    expect(fake.argsOf("agent.preferences.patch")).toHaveLength(0);

    await fillExtension(shell, "ZIP, .apk");
    await app.press("id:editor-save");
    await app.waitUntil(() => storedRules(shell) === "iso=link:bb22\nzip,apk=link:aa11");
    await until("zip, apk");
  });

  test("编辑期间规则在别处变了就不覆盖；删除先确认，只删这一条", async () => {
    const shell = await openSettings({
      page: "browser",
      before: (fake) => withRules(fake, "iso=link:bb22\n# 手写的一行\nzip=link:gone"),
    });
    const { app, fake, until } = shell;
    await until("所选设备已移除，请重新选择");
    await app.press("id:capture-rule-0");
    await app.waitFor("id:capture-rule-extension");
    withRules(fake, "7z=link:aa11\n# 手写的一行\nzip=link:gone");
    await fillExtension(shell, "iso, img");
    await app.press("id:editor-save");
    await until("设置已在其他位置更改");
    expect(storedRules(shell)).toBe("7z=link:aa11\n# 手写的一行\nzip=link:gone");

    app.onDialog((dialog) => dialog.buttons.find((button) => button === "放弃" || button === "删除规则") ?? null);
    await app.press("label:关闭");
    await app.waitFor("id:capture-rule-extension", { state: "gone" });
    await app.press("id:capture-rule-2");
    await app.waitFor("id:editor-remove");
    await app.press("id:editor-remove");
    await app.waitUntil(() => storedRules(shell) === "7z=link:aa11\n# 手写的一行");
  });

  test("编辑规则时换了主机：先问，同意后面板关闭，两台主机的规则都不动", async () => {
    // 时钟由测试推进：连接期间一直在转的圈不会拖慢每一步。
    const shell = await openSettings({ before: (fake) => withRules(fake, "iso=link:bb22"), screen: { clock: {} } });
    const { app, fake, until } = shell;
    // 先按下切换，等 `connect` 才连上，中间继续编辑这部手机上的规则。
    const connect = fake.hold("session.open");
    await app.press("role:tab[/^下载/]");
    await app.press("换到书房");
    await app.press("role:tab[/^设置/]");
    await app.press("id:settings-browser");
    await app.press("id:capture-rule-0");
    await app.waitFor("id:capture-rule-extension");
    await fillExtension(shell, "iso, img");
    app.onDialog(() => "切换");
    connect();
    await app.waitFor("id:capture-rule-extension", { state: "gone" });
    await until("保存在「书房 NAS」上");
    expect(fake.argsOf("agent.preferences.patch")).toEqual([]);
  });

  test("没有能发送的设备时引导去配对", async () => {
    const { app } = await openSettings({
      page: "browser",
      before: (fake) => {
        const core = fake.core();
        core.replace({ ...core.snapshot, cloudDevices: [], linkedDevices: [] });
      },
    });
    expect(app.shows("id:capture-rule-add")).toBe(false);
    expect(app.shows("id:capture-rule-pair")).toBe(true);
  });

  test("连着别的主机又没有设备可选：写明去那台主机上配对，不引导配对这部手机", async () => {
    const { app, says } = await openSettings({
      page: "browser",
      hostId: "nas",
      before: (fake) => {
        const core = fake.core("nas");
        const preferences = { revision: 2, values: { [RULES]: "iso=link:bb22" } };
        core.replace({ ...core.snapshot, cloudDevices: [], linkedDevices: [], preferences });
      },
    });
    expect(says("所选设备已移除，请重新选择")).toBe(true);
    expect(says("请在「书房 NAS」上与其他设备配对")).toBe(true);
    expect(app.shows("id:capture-rule-pair")).toBe(false);

    await app.press("id:capture-rule-0");
    await app.waitFor("id:capture-rule-target");
    const hint = () => app.texts().filter((text) => text.includes("请在「书房 NAS」上与其他设备配对")).length;
    await app.waitUntil(() => hint() === 2);
    expect(says("没有其他可用的云设备或已配对设备")).toBe(false);
  });
});

const item = (patch: Partial<ExportItem> & { taskId: string }): ExportItem => ({
  name: `${patch.taskId}.zip`,
  state: "waiting",
  copied: 0,
  total: 0,
  ...patch,
});

/** 外壳选好文件夹后自己写入偏好。 */
function pickable(fake: FakeHost): void {
  fake.handlers["export.pickTree"] = async (args) => {
    fake.calls.push({ name: "export.pickTree", args });
    await fake.handlers["prefs.set"]({
      values: { "mobile.export_tree": "content://tree/primary%3ABackup", "mobile.export_tree_label": "Backup" },
    });
    return { uri: "content://tree/primary%3ABackup", label: "Backup" };
  };
}

const EXPORTING = { "mobile.export_tree": "content://tree/x", "mobile.export_tree_label": "网盘" };

describe("完成后复制", () => {
  test("选好文件夹后才出现保存方式", async () => {
    const shell = await openSettings({ page: "export", before: pickable });
    const { app, until } = shell;
    expect(app.shows("id:mobile.export_mode")).toBe(false);
    await app.press("id:export-folder");
    await until("Backup");
    await app.press("移动");
    await app.waitUntil(() => savedPrefs(shell)["mobile.export_mode"] === "move");
    await until("确认存好后删除原文件");
  });

  test("取消选择时什么也不变，也不报错", async () => {
    const { app, fake, says } = await openSettings({ page: "export" });
    fake.fail("export.pickTree", new BridgeError("cancelled", "picker dismissed"));
    await app.press("id:export-folder");
    await app.waitUntil(() => fake.argsOf("export.pickTree").length === 1);
    expect(says("picker dismissed")).toBe(false);
    expect(app.shows("id:export-stop")).toBe(false);
  });

  test("失败的写明原因并可重试；授权失效时引导重新选择", async () => {
    const shell = await openSettings({ page: "export", params: { prefs: EXPORTING }, before: pickable });
    const { app, fake, until, says } = shell;
    fake.emit("export.changed", {
      items: [
        item({ taskId: "a", state: "done", sourceKept: true }),
        item({ taskId: "b", state: "copying", copied: 1024 ** 2, total: 4 * 1024 ** 2 }),
        item({ taskId: "c", state: "failed", message: "ENOSPC", text: "所选文件夹的空间不足" }),
        item({ taskId: "d", state: "failed" }),
      ],
    });
    await until("所选文件夹的空间不足");
    expect(says("a.zip")).toBe(false);
    expect(says("已复制 1.0 MB / 4.0 MB")).toBe(true);
    await app.press("id:export-retry-all");
    await app.waitUntil(() => fake.argsOf("export.retry").length === 2);
    expect(fake.argsOf("export.retry")).toEqual([{ taskId: "c" }, { taskId: "d" }]);

    fake.fail("export.retry", new BridgeError("permissionDenied", "tree is gone"));
    await app.press("id:export-retry-d");
    await until("无法访问目标文件夹");
    await app.press("重新选择");
    await app.waitUntil(() => !says("无法访问目标文件夹"));
    expect(fake.argsOf("export.pickTree")).toHaveLength(1);
  });

  test("还有没存好的文件时，停止前先说明后果", async () => {
    const { app, fake } = await openSettings({ page: "export", params: { prefs: EXPORTING } });
    fake.emit("export.changed", { items: [item({ taskId: "a" }), item({ taskId: "b" })] });
    await app.waitFor("id:export-a");
    app.onDialog(() => "取消");
    await app.press("id:export-stop");
    await app.waitUntil(() => app.dialogs().length === 1);
    expect(app.dialogs()[0]?.message).toContain("2 个文件没有存好");
    expect(fake.argsOf("export.clearTree")).toHaveLength(0);

    app.onDialog(() => "停止自动复制");
    await app.press("id:export-stop");
    await app.waitUntil(() => fake.argsOf("export.clearTree").length === 1);
  });
});

describe("手势与习惯", () => {
  test("改成直接删除文件要确认一次；取消则不变", async () => {
    const shell = await openSettings({ page: "gestures" });
    const { app, fake } = shell;
    app.onDialog(() => "取消");
    await app.press("id:delete-behavior-deleteFiles");
    await app.waitUntil(() => app.dialogs().length === 1);
    expect(fake.argsOf("prefs.set")).toHaveLength(0);

    app.onDialog(() => "不再询问");
    await app.press("id:delete-behavior-deleteFiles");
    await app.waitUntil(() => savedPrefs(shell)["mobile.delete_behavior"] === "deleteFiles");
    await app.press("id:delete-behavior-keepFiles");
    await app.waitUntil(() => savedPrefs(shell)["mobile.delete_behavior"] === "keepFiles");
    expect(app.dialogs()).toHaveLength(2);
  });

  test("打开应用先看什么；状态筛选条关着时说明并带去打开它", async () => {
    const shell = await openSettings({ page: "gestures" });
    await shell.app.press("id:open-status-incomplete");
    await shell.app.waitUntil(() => savedPrefs(shell)["ui.downloads.open_status"] === "incomplete");

    const hidden = await openSettings({
      page: "gestures",
      before: (fake) => {
        const core = fake.core();
        const preferences = { revision: 2, values: { "ui.show_sidebar_status": false } };
        core.replace({ ...core.snapshot, preferences });
      },
    });
    expect(hidden.app.shows("id:open-status-incomplete")).toBe(false);
    await hidden.app.press("id:open-status-hidden");
    await hidden.app.waitFor("id:setting-ui.show_sidebar_status");
  });

  test("连着别的主机时不能改常亮：那个键管的是那台主机的休眠", async () => {
    const { app } = await openSettings({ page: "gestures", hostId: "nas" });
    expect(app.shows("id:setting-download.keep_awake")).toBe(false);
    expect(app.shows("id:keep-awake-elsewhere")).toBe(true);
  });
});
