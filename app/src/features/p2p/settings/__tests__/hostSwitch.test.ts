// P2P 设置属于打开它的那台主机：换主机后不带走输入、多选与检测结果；别处同时改的内容不丢。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import { setConfig } from "../../../settings/host/__tests__/harness";
import { settingIds, words } from "../../../settings/services/__tests__/words";
import { entry, openP2p, startSwitch } from "./harness";

const LIST = "bt_custom_trackers";
const [A, B, C, D] = ["udp://a.example:1", "udp://b.example:1", "udp://c.example:1", "udp://d.example:1"];
const lines = (...entries: (string | undefined)[]) => entries.join("\n");

describe("清单", () => {
  test("后台换主机先问；同意后编辑页换成新主机的清单，旧草稿不写进去", async () => {
    const shell = await openP2p({ page: "btPeers", config: { [LIST]: lines(A, B) }, before: (fake) => setConfig(fake, "nas", { [LIST]: lines(C) }) });
    const { app, fake, config } = shell;
    const nas = () => fake.core("nas").snapshot.daemon.config.values[LIST];
    const finish = await startSwitch(shell, "btPeers");
    await app.waitFor(`id:setting-${LIST}`);
    await app.press(`id:setting-${LIST}`);
    await app.waitFor("id:p2p-list-text");
    await app.clear("id:p2p-list-text");
    await app.type("id:p2p-list-text", lines(A, B, D));
    const asked: string[] = [];
    app.onDialog((dialog) => {
      asked.push(dialog.message ?? "");
      return "切换";
    });
    await finish();
    await app.waitFor("1 条");
    expect(asked).toEqual(["已连上「书房 NAS」。现在切换会丢掉「默认 Tracker」里没保存的内容。"]);
    expect(app.value("id:p2p-list-text")).toBe(C);
    await app.clear("id:p2p-list-text");
    await app.type("id:p2p-list-text", lines(C, D));
    await app.press("id:p2p-list-save");
    await app.waitUntil(() => nas() === lines(C, D));
    expect(config()[LIST]).toBe(lines(A, B));
  });

  test("编辑期间别处加的一条留着，删掉的不回来", async () => {
    const { app, fake, config } = await openP2p({ page: "btPeers", config: { [LIST]: lines(A, B) } });
    await app.waitFor(`id:setting-${LIST}`);
    await app.press(`id:setting-${LIST}`);
    await app.waitFor("id:p2p-list-text");
    setConfig(fake, "local", { [LIST]: lines(A, B, C) });
    await app.clear("id:p2p-list-text");
    await app.type("id:p2p-list-text", lines(B, D));
    await app.press("id:p2p-list-save");
    await app.waitUntil(() => config()[LIST] === lines(B, C, D));
  });
});

test("离开页面后才保存失败的数值，用提示条说明", async () => {
  const { app, fake, says } = await openP2p({ page: "btPort" });
  await app.waitFor("id:setting-bt_max_connections");
  fake.fail("daemon.config.patch", new BridgeError("io", "disk full"), Infinity);
  fake.fail("agent.preferences.patch", new BridgeError("io", "disk full"), Infinity);
  await app.clear("id:setting-bt_max_connections");
  await app.type("id:setting-bt_max_connections", "321");
  await app.back();
  await app.waitUntil(() => says("全部任务") && says("没有保存"));
});

test("封禁名单的多选不带到新主机", async () => {
  const shell = await openP2p({ page: "btBans", entries: [entry(1), entry(2)] });
  const { app, fake } = shell;
  const finish = await startSwitch(shell, "btBans");
  await app.waitFor("id:guard-entry:2");
  await app.press("id:guard-more");
  await app.press("选择");
  await app.waitFor("id:guard-release-picked");
  await app.press("全选");
  await finish();
  await app.waitFor("id:guard-release-picked", { state: "gone" });
  await app.waitFor("id:guard-entry:2");
  expect(fake.argsOf("daemon.bt.guard.entries.remove")).toEqual([]);
});

test("换主机后不保留 eD2K 检测结果", async () => {
  const shell = await openP2p({ page: "ed2k" });
  const { app, fake, says } = shell;
  fake.core("local").respond("daemon.ed2k.idCheck", () => {
    throw new Error("没有服务器应答");
  });
  const finish = await startSwitch(shell, "ed2k");
  await app.waitFor("id:ed2k-id-run");
  await app.press("id:ed2k-id-run");
  await app.waitUntil(() => says("未能登录任何服务器"));
  await finish();
  await app.waitUntil(() => !says("未能登录任何服务器"));
});

test("单独代理不显示账号密码", async () => {
  for (const key of ["proxy_protocol_bt", "proxy_protocol_ed2k"]) {
    const { app } = await openP2p({ page: "proxyProtocols", config: { [key]: "socks5://me:hunter2@10.0.0.2:1080" } });
    await app.waitFor(`id:setting-${key}`);
    expect(app.value(`id:setting-${key}`)).toBe("socks5://10.0.0.2:1080");
  }
});

/** 让受开关控制的条目全部显示。 */
const ALL_SHOWN = Object.fromEntries(
  ["bt_enabled", "bt_tracker_sub_enabled", "bt_seed_enabled", "bt_proxy_enabled", "bt_enable_utp", "bt_i2p_enabled", "bt_guard_enabled", "bt_guard_cloud_enabled", "ed2k_server_sub_enabled", "ed2k_enable_kad"].map((key) => [key, "true"]),
);

test("搜索词与页面上的设置一一对应", async () => {
  for (const [page, ready, folded, last] of [
    ["bt", "bt_enabled", null, "bt_seed_max_active"],
    ["btStop", "bt_seed_limit_operator", null, "bt_seed_then_action"],
    ["btPort", "bt_port_start", null, "bt_upload_slots"],
    ["btPeers", "bt_custom_trackers", null, "bt_enable_webseed"],
    ["btI2p", "bt_i2p_enabled", null, "bt_i2p_mixed"],
    ["btGuard", "bt_guard_enabled", "id:guard-tuning", "bt_guard_skip_lan"],
    ["ed2k", "ed2k_enable_kad", null, "ed2k_enable_upnp"],
    ["ed2kServers", "ed2k_server_list", null, "ed2k_server_sub_urls"],
    ["ed2kNodes", "ed2k_nodes_dat_url", null, "ed2k_nodes_dat_url"],
    ["proxyProtocols", "proxy_protocol_http", null, "bt_proxy_peers"],
    ["speed", "speed_limit_bytes", null, "upload_limit_bytes"],
  ] as const) {
    const shell = await openP2p({ page, config: ALL_SHOWN });
    await shell.app.waitFor(`id:setting-${ready}`);
    if (folded !== null) await shell.app.press(folded);
    await shell.app.waitFor(`id:setting-${last}`);
    const shown = new Set(settingIds(shell.app.layoutTree()));
    const known = new Set((await words(shell)).filter((word) => word.page === page && word.focus !== "").map(({ focus }) => focus));
    expect({ page, unsearchable: [...shown].filter((id) => !known.has(id)) }).toEqual({ page, unsearchable: [] });
    expect({ page, nowhere: [...known].filter((id) => !shown.has(id)) }).toEqual({ page, nowhere: [] });
  }
});

test("搜到收起分组里的条目时，展开并定位", async () => {
  for (const key of ["bt_guard_ipv6_prefix", "bt_guard_excess_ratio_pct"]) {
    const shell = await openP2p({ page: "bt", config: ALL_SHOWN, screen: { height: 9000 } });
    const { app } = shell;
    const word = (await words(shell)).find(({ focus }) => focus === key);
    await app.press(word?.label ?? "");
    await app.waitFor("id:setting-glow");
    expect(app.shows(`id:setting-${key}`)).toBe(true);
  }
});

test("条目被开关隐藏时，指向最外层没打开的开关；整页依赖开关时说明原因", async () => {
  const shell = await openP2p({ page: "bt", config: { ...ALL_SHOWN, bt_tracker_sub_enabled: "false", bt_guard_enabled: "false", ed2k_enable_kad: "false" } });
  const hidden = (await words(shell)).filter(({ note, page }) => note !== "" && /^(bt|ed2k)/.test(page));
  expect(new Set(hidden.map(({ focus }) => focus))).toEqual(new Set(["bt_tracker_sub_enabled", "bt_guard_enabled"]));
  await shell.app.press("打开 ed2kNodes");
  await shell.app.waitFor("需先开启「Kad 网络」");
});
