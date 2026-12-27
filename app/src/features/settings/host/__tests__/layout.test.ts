import { describe, expect, test } from "nsh/test";
import { overflowing } from "../../../devices/__tests__/harness";
import { openHost, rule } from "./harness";

const LONG = "a-very-long-unbroken-value-0123456789-".repeat(6);
const CONFIG = {
  default_save_dir: `/storage/1281-D69C/${LONG}`,
  proxy_mode: "manual",
  proxy_host: LONG,
  proxy_port: "1080",
  default_segments: "300",
  cdn_multi_enabled: "true",
  proxy_rules: JSON.stringify([
    rule({ id: "a", name: LONG, pattern: LONG }),
    rule({ id: "b", action: "custom", proxy: `socks5://user:pass@${LONG}:1080` }),
  ]),
  site_user_agent_rules: JSON.stringify([{ domain: LONG, includeSubdomains: true, userAgent: LONG }]),
  site_request_headers: JSON.stringify([{ origin: `https://${LONG}`, headers: { Referer: LONG } }]),
};
const PREFERENCES = { "download.save_dir_history": [`/storage/${LONG}`] };
const WINDOWS = [
  { width: 320, height: 640, fontScale: 1 },
  { width: 320, height: 640, fontScale: 1.6 },
  { width: 840, height: 900, fontScale: 1 },
];

for (const screen of WINDOWS) {
  describe(`${screen.width} 宽，字号 ${screen.fontScale}`, () => {
    test("各页设置放得下很长的值", async () => {
      for (const [page, ready] of [
        ["tasks", "id:setting-max_concurrent_tasks"],
        ["files", "id:setting-default_save_dir"],
        ["speed", "id:setting-speed_limit_bytes"],
        ["boost", "id:setting-cdn_multi_enabled"],
        ["proxy", "id:setting-proxy_mode"],
        ["proxyServer", "id:setting-proxy_host"],
        ["proxyProtocols", "id:setting-proxy_protocol_http"],
        ["sites", "id:global-agent"],
        ["siteUa", "id:site-agent-add"],
        ["siteHeaders", "id:site-headers-add"],
        ["categories", "id:category-add"],
      ] as const) {
        const shell = await openHost({ page, config: CONFIG, preferences: PREFERENCES, screen });
        await shell.app.waitFor(ready);
        expect({ page, found: overflowing(shell, screen.width) }).toEqual({ page, found: [] });
      }
    });

    test("规则列表与编辑面板", async () => {
      const shell = await openHost({ page: "proxyRules", config: CONFIG, screen });
      const { app, says } = shell;
      await app.waitFor("id:proxy-rule-b");
      expect(overflowing(shell, screen.width)).toEqual([]);
      await app.press("id:proxy-rule-b");
      await app.waitFor("id:rule-proxy");
      expect(says("user:pass")).toBe(false);
      expect(overflowing(shell, screen.width)).toEqual([]);
    });

    test("分类编辑面板", async () => {
      const shell = await openHost({ page: "categories", screen });
      await shell.app.waitFor("id:category-add");
      await shell.app.press("id:category-add");
      await shell.app.waitFor("id:category-name");
      expect(overflowing(shell, screen.width)).toEqual([]);
    });
  });
}
