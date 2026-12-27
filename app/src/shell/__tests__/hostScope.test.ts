// 属于某台主机的页面与面板：切换在后台完成时，用户正开着旧主机的内容。
import { expect, test } from "nsh/test";
import { BridgeError } from "../../bridge/error";
import { createFakeHost } from "../../bridge/fake/host";
import { openFixture } from "./harness";

/** 从书房 NAS 开始；`switchToLocal` 在后台换到本机。 */
async function openOnNas() {
  const fake = createFakeHost({ currentId: "nas" });
  const shell = await openFixture(fake, "./fixtures/hostScope.tsx");
  const folderOf = (hostId: string) => fake.core(hostId).snapshot.daemon.config.values.default_save_dir;
  return {
    ...shell,
    folderOf,
    original: { nas: folderOf("nas"), local: folderOf("local") },
    switchToLocal: () => shell.app.host.send("test.switchHost", "local"),
  };
}

test("页面：没提交的输入交给原来的主机，新主机从头开始", async () => {
  const { app, says, until, folderOf, original, switchToLocal } = await openOnNas();
  await app.press("打开队列");
  await app.type("id:filter", "电影");
  await app.clear("id:folder");
  await app.type("id:folder", "/nas/a");
  await switchToLocal();
  await until("队列 本机");
  expect(app.value("id:filter")).toBe("");
  expect(app.value("id:folder")).toBe(original.local);
  await app.waitUntil(() => folderOf("nas") === "/nas/a");
  expect(folderOf("local")).toBe(original.local);
  await app.back();
  await until("记录 离开时提交 书房 NAS /nas/a；离开 书房 NAS；离开 本机");
  expect(says("回车")).toBe(false);
});

test("页面：转屏不提交也不丢；回车提交一次，之后离开不再提交", async () => {
  const { app, until, folderOf, original } = await openOnNas();
  await app.press("打开队列");
  await app.type("id:filter", "电影");
  await app.clear("id:folder");
  await app.type("id:folder", "/nas/b");
  await app.setViewport(1000, 700);
  await app.waitFor("id:folder");
  expect(app.value("id:filter")).toBe("电影");
  expect(app.value("id:folder")).toBe("/nas/b");
  expect(folderOf("nas")).toBe(original.nas);
  await app.submit("id:folder");
  await app.setViewport(390, 844);
  await app.waitFor("id:folder");
  await app.back();
  await until("记录 回车提交 书房 NAS /nas/b；离开 书房 NAS");
});

test("从没连上过：二级页写明哪一台、为什么，重试连上后显示内容；还在连接时不说连不上", async () => {
  const fake = createFakeHost({ currentId: "nas" });
  fake.fail("session.open:nas", new BridgeError("unavailable", "connection refused", { retryable: true }), Number.POSITIVE_INFINITY);
  const { app, says, until } = await openFixture(fake, "./fixtures/hostScope.tsx");
  await app.press("打开队列");
  await until("还没有连上「书房 NAS」");
  expect(app.shows("id:folder")).toBe(false);

  fake.heal("session.open:nas");
  const release = fake.hold("session.open");
  await app.press("重试");
  await app.waitUntil(() => !says("还没有连上"));
  release();
  await app.waitFor("id:folder");
});

test("面板：换主机就关闭，输入一半的内容仍交给原来的主机；排队中的旧主机面板不再出现", async () => {
  const { app, says, until, folderOf, original, switchToLocal } = await openOnNas();
  await app.press("连开三个面板");
  await until("移动面板 书房 NAS");
  await app.clear("id:folder");
  await app.type("id:folder", "/nas/c");
  await switchToLocal();
  await until("新建面板");
  expect(says("面板记录 打开移动面板；离开时提交 书房 NAS /nas/c")).toBe(true);
  expect(says("打开删除面板")).toBe(false);
  await app.waitUntil(() => folderOf("nas") === "/nas/c");
  expect(folderOf("local")).toBe(original.local);
});
