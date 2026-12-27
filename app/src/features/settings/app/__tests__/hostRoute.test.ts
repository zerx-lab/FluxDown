// 从真实的设置路由打开主机设置页：内容属于哪台主机、没连上时显示什么、失败原因留多久。
import { expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import { openSettings, type SettingsOptions } from "./harness";

const KEY = "log_max_size_mb";
const SIZE = `id:setting-${KEY}`;

/** 打开「日志与诊断」，在日志大小里填一个数，不按回车。 */
async function typing(text: string, options?: SettingsOptions) {
  const shell = await openSettings({ page: "maintenance", ...options });
  await shell.app.clear(SIZE);
  await shell.app.type(SIZE, text);
  const stored = (hostId: string) => shell.fake.core(hostId).snapshot.daemon.config.values[KEY];
  return { ...shell, stored };
}

test("输入一半时后台换了主机：存到原来那台，页面换成新主机的值", async () => {
  const { app, stored } = await typing("64", { hostId: "nas" });
  await app.host.send("test.switchHost", "local");
  await app.waitUntil(() => app.value(SIZE) === "10");
  await app.waitUntil(() => stored("nas") === "64");
  expect(stored("local")).toBeUndefined();
});

test("换主机时填的数字不合法：两台都不改，提示条写明是哪台主机的哪一项", async () => {
  const { app, until, stored } = await typing("0", { hostId: "nas" });
  await app.host.send("test.switchHost", "local");
  await until("「书房 NAS」的「大小上限」没有保存");
  expect(stored("nas")).toBeUndefined();
  expect(stored("local")).toBeUndefined();
});

test("从没连上过的主机：不拿默认值当它的设置；重试连上后显示真正的值", async () => {
  const { app, fake, says, until } = await openSettings({
    hostId: "nas",
    before: (fake) => fake.fail("session.open:nas", new BridgeError("unavailable", "connect timed out"), Infinity),
  });
  expect(says("不使用代理")).toBe(false);
  await app.press("id:settings-doctor");
  await app.press("id:settings-maintenance");
  expect(says("还没有连上「书房 NAS」")).toBe(true);
  expect(app.shows(SIZE)).toBe(false);

  fake.heal("session.open:nas");
  await app.press("role:button[重试]");
  await app.waitFor(SIZE);
  await app.back();
  await app.back();
  await until("不使用代理");
});

test("没有保存成功的原因：转屏后还在，离开页面后不再显示", async () => {
  const { app, fake, says, until } = await typing("64");
  fake.fail("daemon.config.patch", new BridgeError("ioError", "disk full"));
  await app.submit(SIZE);
  await until("操作失败");
  await app.setViewport(1000, 4000);
  await until("操作失败");
  await app.setViewport(390, 4000);
  await app.waitFor(SIZE);
  await app.back();
  await app.press("id:settings-maintenance");
  await app.waitFor(SIZE);
  expect(says("操作失败")).toBe(false);
});
