import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import type { DiagnosticsReportDto } from "../../../../shared/protocol";
import { ENDPOINTS_KEY, parseEndpoints } from "../../../../shared/webhooks";
import { retype } from "../../host/__tests__/harness";
import { OLD_KEY, openService } from "./harness";

const NEW_KEY = "BrandNewKey456";
const endpoint = { id: "e1", name: "家里", preset: "custom", url: "https://hook.example/a", enabled: true, events: ["task.completed"], queueId: "", headers: {}, bodyTemplate: "", signSecret: "", allowHttp: false, useProxy: false };

describe("访问密钥", () => {
  test("默认遮住；验证身份后才显示；复制标记为敏感", async () => {
    const { app, fake, says, until } = await openService({ page: "api" });
    await app.waitFor("id:api-key-reveal");
    expect(app.layout("id:api-key-reveal")?.y).toBe(app.layout("id:api-key-copy")?.y);
    expect(says(OLD_KEY)).toBe(false);
    expect(fake.argsOf("agent.gateway.revealToken")).toHaveLength(0);
    await app.press("id:api-key-reveal");
    await until(OLD_KEY);
    expect(fake.argsOf("secure.authenticate")).toHaveLength(1);
    await app.press("id:api-key-copy");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    expect(fake.argsOf("clipboard.write")).toEqual([{ text: OLD_KEY, sensitive: true }]);
  });

  test("没有通过身份验证就不读取", async () => {
    const { app, fake } = await openService({ page: "api", before: (host) => (host.handlers["secure.authenticate"] = () => Promise.resolve({ ok: false })) });
    await app.waitFor("id:api-key-copy");
    await app.press("id:api-key-copy");
    expect(fake.argsOf("agent.gateway.revealToken")).toHaveLength(0);
    expect(fake.argsOf("clipboard.write")).toHaveLength(0);
  });

  test("换好后手机保存的密钥一起换", async () => {
    const { app, fake, key, until } = await openService({ page: "api" });
    await app.waitFor("id:api-key-change");
    await app.press("id:api-key-change");
    await retype({ app }, "id:api-key-draft", NEW_KEY);
    await until("访问密钥已更换");
    expect(key()).toBe(NEW_KEY);
    expect(fake.argsOf("hosts.update")).toEqual([{ id: "nas", accessKey: NEW_KEY }]);
  });

  test("主机拒绝时说明旧密钥仍有效，手机保存的不动", async () => {
    const { app, fake, key, until } = await openService({ page: "api" });
    await app.waitFor("id:api-key-change");
    await app.press("id:api-key-change");
    await app.waitFor("id:api-key-draft");
    fake.fail("agent.gateway.patch", new BridgeError("invalidArgument", "refused"));
    await retype({ app }, "id:api-key-draft", NEW_KEY);
    await until("没有更换");
    expect(key()).toBe(OLD_KEY);
    expect(fake.argsOf("hosts.update")).toHaveLength(0);
  });

  test("没收到答复时用新密钥连接一次来确认", async () => {
    const { app, fake, until } = await openService({ page: "api" });
    await app.waitFor("id:api-key-change");
    await app.press("id:api-key-change");
    await app.waitFor("id:api-key-draft");
    fake.fail("agent.gateway.patch", new BridgeError("timeout", "no answer"), Infinity);
    fake.fail("hosts.update", new BridgeError("unauthorized", "bad key"));
    await retype({ app }, "id:api-key-draft", NEW_KEY);
    await until("没有更换");
    expect(fake.argsOf("hosts.update")).toEqual([{ id: "nas", accessKey: NEW_KEY, verify: true }]);
  });

  test("主机已换、手机没存下：只重试手机这一半", async () => {
    const { app, fake } = await openService({ page: "api" });
    await app.waitFor("id:api-key-change");
    await app.press("id:api-key-change");
    await app.waitFor("id:api-key-draft");
    fake.fail("hosts.update", new BridgeError("io", "disk full"));
    const asked: string[] = [];
    app.onDialog((dialog) => {
      asked.push(dialog.title ?? "");
      return "复制新密钥";
    });
    await retype({ app }, "id:api-key-draft", NEW_KEY);
    await app.waitFor("保存到这台设备");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    expect(asked[0]).toContain("书房 NAS");
    expect(fake.argsOf("clipboard.write")).toEqual([{ text: NEW_KEY, sensitive: true }]);
    await app.press("id:api-key-submit");
    await app.waitFor("id:api-key-done");
    expect(fake.argsOf("agent.gateway.patch")).toHaveLength(1);
    expect(fake.argsOf("hosts.update")).toHaveLength(2);
  });
});

describe("API 服务", () => {
  test("开关失败时恢复原值并写明原因", async () => {
    const { app, fake, core } = await openService({ page: "api" });
    await app.waitFor("id:api-mcpEnabled");
    fake.fail("agent.gateway.patch", new BridgeError("internal", "write failed: EACCES"));
    await app.press("id:api-mcpEnabled");
    await app.waitFor("操作失败，请重试。");
    expect(core.snapshot.gateway.mcpEnabled).toBe(false);
    await app.press("id:api-mcpEnabled");
    await app.waitFor("id:api-mcp-config");
    expect(core.snapshot.gateway.mcpEnabled).toBe(true);
  });

  test("换端口后手机保存的地址跟着换", async () => {
    const { app, fake } = await openService({ page: "api" });
    app.onDialog(() => "更改端口");
    await retype({ app }, "id:api-port", "18000");
    await app.waitUntil(() => fake.argsOf("hosts.update").length === 1);
    expect(fake.argsOf("agent.gateway.patch")).toEqual([{ port: 18000 }]);
    expect(fake.argsOf("hosts.update")).toEqual([{ id: "nas", endpoint: "http://192.168.1.20:18000" }]);
  });

  test("本机不提供，并说明在哪里可用", async () => {
    const { app, until } = await openService({ page: "api", hostId: "local" });
    await until("这台设备不对外提供 API 服务。切换到电脑或 NAS 上的主机后可用。");
    expect(app.shows("id:api-key-reveal")).toBe(false);
  });
});

describe("Webhook", () => {
  test("停用一个目标只改它自己", async () => {
    const other = { ...endpoint, id: "e2", name: "公司" };
    const { app, config } = await openService({ page: "webhooks", config: { [ENDPOINTS_KEY]: JSON.stringify([endpoint, other]) } });
    await app.waitFor("id:webhook-toggle:e1");
    await app.press("id:webhook-toggle:e1");
    await app.waitUntil(() => parseEndpoints(config()[ENDPOINTS_KEY])[0]?.enabled === false);
    expect(parseEndpoints(config()[ENDPOINTS_KEY]).map(({ id, enabled }) => [id, enabled])).toEqual([["e1", false], ["e2", true]]);
  });
});

const report: DiagnosticsReportDto = {
  generatedAtUnixMs: Date.now(),
  appVersion: "0.9.0",
  platform: "linux",
  agentDataDir: "/data",
  daemonConnected: true,
  checks: [
    { id: "log_dir", target: "/data/logs", level: "ok", detail: "可以写入", hint: "", repair: null },
    { id: "nmh_binary", target: "", level: "error", detail: "桌面专用", hint: "", repair: null },
    { id: "component", target: "ffmpeg", level: "error", detail: "不能执行", hint: "", repair: { action: "fix_component", target: "ffmpeg" } },
  ],
};

describe("日志与诊断", () => {
  test("只列与主机有关的检查，修复后重新诊断", async () => {
    const { app, fake, says } = await openService({
      page: "maintenance",
      before: (host) => {
        host.core("nas").respond("agent.diagnostics.run", () => report);
        host.core("nas").respond("agent.diagnostics.repair", () => ({ ok: true }));
      },
    });
    await app.waitFor("id:maintenance-run");
    await app.press("id:maintenance-run");
    await app.waitFor("id:maintenance-repair:component");
    expect(says("桌面专用")).toBe(false);
    await app.press("id:maintenance-repair:component");
    await app.waitUntil(() => fake.argsOf("agent.diagnostics.run").length === 2);
    expect(fake.argsOf("agent.diagnostics.repair")).toEqual([{ action: "fix_component", target: "ffmpeg" }]);
  });

  test("配对添加的主机不能取日志，写明原因", async () => {
    const { app, fake, until } = await openService({ page: "maintenance", hostId: "desk", before: (host) => host.heal("session.open:desk") });
    await until("没有访问密钥");
    await app.press("id:maintenance-export").catch(() => undefined);
    expect(fake.argsOf("diagnostics.exportLogs")).toHaveLength(0);
  });
});
