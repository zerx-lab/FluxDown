import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import { parseClientRules } from "../../../../shared/settings";
import { signedIn } from "../../../account/__tests__/harness";
import { retype } from "../../../settings/host/__tests__/harness";
import { entry, openP2p } from "./harness";

const REPORT = "bt_guard_report_enabled";

describe("上报证据", () => {
  test("默认关；没有同意就不写入", async () => {
    const { app, config } = await openP2p({
      page: "btGuard",
      before: (fake) => fake.core().replace({ ...fake.core().snapshot, session: signedIn() }),
    });
    await app.waitFor(`id:setting-${REPORT}`);
    expect(config()[REPORT] ?? "false").toBe("false");
    let answer = "取消";
    const asked: string[] = [];
    app.onDialog((dialog) => {
      asked.push(dialog.title ?? "");
      return answer;
    });
    await app.press(`id:setting-${REPORT}`);
    await app.waitUntil(() => asked.length === 1);
    expect(config()[REPORT] ?? "false").toBe("false");
    answer = "同意并开启";
    await app.press(`id:setting-${REPORT}`);
    await app.waitUntil(() => config()[REPORT] === "true");
    expect(asked).toHaveLength(2);
  });

  test("没有登录时不能开启，给出登录入口", async () => {
    const { app } = await openP2p({
      page: "btGuard",
      before: (fake) => fake.core().replace({ ...fake.core().snapshot, session: null }),
    });
    await app.waitFor("id:guard-sign-in");
    await app.press(`id:setting-${REPORT}`).catch(() => undefined);
    expect(app.shows("同意并开启")).toBe(false);
  });
});

describe("封禁名单", () => {
  test("云端条目不能解除，全选只选能解除的", async () => {
    const { app, fake, until } = await openP2p({ page: "btGuard", entries: [entry(1), entry(2, { layer: "auto" }), entry(3, { layer: "cloud" })] });
    await app.waitFor("id:guard-bans-open");
    await app.press("id:guard-bans-open");
    await app.waitFor("id:guard-entry:3");
    await app.press("id:guard-more");
    await app.press("选择");
    await app.waitFor("id:guard-release-picked");
    await app.press("全选");
    app.onDialog(() => "解除");
    await app.press("id:guard-release-picked");
    await until("已解除 2 条");
    expect(fake.argsOf("daemon.bt.guard.entries.remove")).toEqual([{ ids: [1, 2] }]);
    await app.waitFor("id:guard-entry:1", { state: "gone" });
    expect(app.shows("id:guard-entry:3")).toBe(true);
  });

  test("地址写错时不提交", async () => {
    const { app, fake, until } = await openP2p({ page: "btGuard" });
    await app.waitFor("id:guard-bans-open");
    await app.press("id:guard-bans-open");
    await app.waitFor("id:guard-add");
    await app.press("id:guard-add");
    await app.waitFor("id:guard-add-address");
    await app.type("id:guard-add-address", "1.2.3.999");
    await app.press("id:guard-add-save");
    await until("不是有效的 IP 地址或 CIDR 网段");
    expect(fake.argsOf("daemon.bt.guard.entries.add")).toHaveLength(0);
  });
});

test("新增客户端规则写进配置", async () => {
  const { app, config } = await openP2p({ page: "btGuard" });
  await app.waitFor("id:setting-bt_guard_client_rules");
  await app.press("id:setting-bt_guard_client_rules");
  await app.waitFor("id:guard-rule-add");
  await app.press("id:guard-rule-add");
  await app.waitFor("id:guard-rule-value");
  await app.type("id:guard-rule-value", "-XL");
  await app.press("id:guard-rule-save");
  await app.waitUntil(() => parseClientRules(config().bt_guard_client_rules).some((rule) => rule.value === "-XL"));
});

describe("BT", () => {
  test("端口起点越过终点时一起移动，范围始终有效", async () => {
    const { app, config } = await openP2p({ page: "bt", config: { bt_port_start: "6881", bt_port_end: "6891" } });
    await retype({ app }, "id:setting-bt_port_start", "7000");
    await app.waitUntil(() => config().bt_port_start === "7000");
    expect(config().bt_port_end).toBe("7000");
  });

  test("保存失败时恢复原值并写明原因", async () => {
    const { app, fake, config } = await openP2p({ page: "bt" });
    await app.waitFor("id:setting-bt_enable_lsd");
    fake.fail("daemon.config.patch", new BridgeError("io", "disk full"));
    fake.fail("agent.preferences.patch", new BridgeError("io", "disk full"));
    await app.press("id:setting-bt_enable_lsd");
    await app.waitFor("操作失败，请重试。");
    expect(config().bt_enable_lsd ?? "true").toBe("true");
  });
});

test("eD2K 检测失败写明原因，可以再试", async () => {
  const { app, fake, until } = await openP2p({ page: "ed2k" });
  await app.waitFor("id:ed2k-id-run");
  fake.fail("daemon.ed2k.idCheck", new BridgeError("timeout", "no server answered"));
  await app.press("id:ed2k-id-run");
  await until("未能登录任何服务器");
  await app.waitFor("id:ed2k-id-run");
});
