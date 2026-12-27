import { describe, expect, test } from "nsh/test";
import { overflowing } from "../../../devices/__tests__/harness";
import { entry, openP2p } from "./harness";

const LONG = "a-very-long-unbroken-value-0123456789-".repeat(6);
const CONFIG = {
  bt_custom_trackers: `udp://${LONG}:80`,
  bt_proxy_enabled: "true",
  proxy_protocol_bt: `socks5://${LONG}:1080`,
  proxy_protocol_ed2k: `socks5://${LONG}:1080`,
  bt_guard_client_rules: JSON.stringify([{ id: "r1", enabled: true, field: "clientName", op: "contains", value: LONG, action: "ban", when: "always", banMinutes: 60, reason: LONG }]),
};
const WINDOWS = [
  { width: 320, height: 640, fontScale: 1 },
  { width: 320, height: 640, fontScale: 1.6 },
  { width: 840, height: 900, fontScale: 1 },
];

for (const screen of WINDOWS) {
  describe(`${screen.width} 宽，字号 ${screen.fontScale}`, () => {
    test("三页设置放得下很长的值", async () => {
      for (const [page, ready] of [
        ["bt", "id:setting-bt_enabled"],
        ["btStop", "id:setting-bt_seed_ratio_limit"],
        ["btPort", "id:setting-bt_port_start"],
        ["btPeers", "id:setting-bt_custom_trackers"],
        ["btI2p", "id:setting-bt_i2p_enabled"],
        ["btGuard", "id:setting-bt_guard_enabled"],
        ["ed2k", "id:ed2k-id-run"],
        ["ed2kServers", "id:setting-ed2k_server_list"],
        ["ed2kNodes", "id:setting-ed2k_nodes_dat_url"],
      ] as const) {
        const shell = await openP2p({ page, config: CONFIG, screen });
        await shell.app.waitFor(ready);
        expect(overflowing(shell, screen.width)).toEqual([]);
      }
    });

    test("名单与规则", async () => {
      const shell = await openP2p({ page: "btBans", config: CONFIG, entries: [entry(1, { cidr: "2001:db8:1234:5678:9abc::/64", reason: LONG, rule: "excessive", remainingSecs: 90 })], screen });
      await shell.app.waitFor("id:guard-entry:1");
      expect(overflowing(shell, screen.width)).toEqual([]);
    });
  });
}
