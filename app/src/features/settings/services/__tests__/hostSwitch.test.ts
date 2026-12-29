// 页面、面板和输入属于打开它们的那台主机；发出去的请求没有结果时说清楚。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import type { DiagnosticsReportDto } from "../../../../shared/protocol";
import { ENDPOINTS_KEY, parseEndpoints } from "../../../../shared/webhooks";
import { retype, setConfig } from "../../host/__tests__/harness";
import { OLD_KEY, openService } from "./harness";
import { words } from "./words";

const NEW_KEY = "BrandNewKey456";
const endpoint = { id: "e1", name: "家里", preset: "custom", url: "https://hook.example/a", enabled: true, events: ["task.completed"], queueId: "", headers: {}, bodyTemplate: "", signSecret: "old", allowHttp: false, useProxy: false };

type Service = Awaited<ReturnType<typeof openService>>;

/** 先按下换到「工作站」，等返回的函数才连上，中间可以继续操作旧主机的页面。 */
async function startSwitch({ app, fake }: Service, page: string): Promise<() => Promise<void>> {
  await app.back();
  const release = fake.hold("session.open");
  await app.press("换到工作站");
  await app.press(`打开 ${page}`);
  return async () => {
    release();
    await app.waitUntil(() => fake.sessions("desk") > 0);
  };
}

/** 让「工作站」也提供 API 服务；返回它收到的改动。 */
function openDesk({ fake }: Service): unknown[] {
  const received: unknown[] = [];
  fake.heal("session.open:desk");
  const desk = fake.core("desk");
  desk.hello.capabilities.push("agent.gateway");
  desk.push({ type: "gatewayChanged", data: { ...desk.snapshot.gateway, userTokenConfigured: true } });
  desk.respond("agent.gateway.revealToken", () => ({ userToken: "DeskKey789" }));
  desk.respond("agent.gateway.patch", (params) => {
    received.push(params);
    return desk.snapshot.gateway;
  });
  return received;
}

describe("换主机", () => {
  test("更换密钥的面板打开后换了主机，仍换原来那台的", async () => {
    const shell = await openService({ page: "api" });
    const { app, fake, key } = shell;
    const desk = openDesk(shell);
    const finish = await startSwitch(shell, "api");
    await app.waitFor("id:api-key-change");
    await app.press("id:api-key-change");
    await app.waitFor("id:api-key-draft");
    await finish();
    await retype(shell, "id:api-key-draft", NEW_KEY);
    await app.waitFor("id:api-key-done");
    expect(key()).toBe(NEW_KEY);
    expect(desk).toEqual([]);
    expect(fake.argsOf("hosts.update")).toEqual([{ id: "nas", accessKey: NEW_KEY }]);
  });

  test("已显示的密钥随旧主机的页面收起，复制到的是新主机的", async () => {
    const shell = await openService({ page: "api" });
    const { app, fake, says } = shell;
    openDesk(shell);
    const finish = await startSwitch(shell, "api");
    await app.waitFor("id:api-key-reveal");
    await app.press("id:api-key-reveal");
    await app.waitUntil(() => says(OLD_KEY));
    await finish();
    await app.waitUntil(() => !says(OLD_KEY));
    await app.waitFor("id:api-key-copy");
    await app.press("id:api-key-copy");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    expect(fake.argsOf("clipboard.write")).toEqual([{ text: "DeskKey789", sensitive: true }]);
  });

  test("没提交的端口确认后改在原来那台", async () => {
    const shell = await openService({ page: "api" });
    const { app, core } = shell;
    const desk = openDesk(shell);
    const asked: string[] = [];
    app.onDialog((dialog) => {
      asked.push(dialog.title ?? "");
      return "更改端口";
    });
    const patches: unknown[] = [];
    core.respond("agent.gateway.patch", (params) => {
      patches.push(params);
      return core.snapshot.gateway;
    });
    const finish = await startSwitch(shell, "api");
    await app.waitFor("id:api-port");
    await app.clear("id:api-port");
    await app.type("id:api-port", "18000");
    await finish();
    await app.waitUntil(() => patches.length === 1);
    expect(asked).toEqual(["把「书房 NAS」的端口改为 18000？"]);
    expect(patches).toEqual([{ port: 18000 }]);
    expect(desk).toEqual([]);
  });

  test("新主机上没有正在编辑的目标时说明，不当成新增", async () => {
    const shell = await openService({ page: "webhooks", config: { [ENDPOINTS_KEY]: JSON.stringify([endpoint]) } });
    const { app, fake, until } = shell;
    fake.heal("session.open:desk");
    const finish = await startSwitch(shell, "webhooks");
    await app.waitFor("id:webhook:e1");
    await app.press("id:webhook:e1");
    await app.waitFor("id:webhook-name");
    await finish();
    await until("「工作站」上没有这个推送目标");
    expect(app.shows("id:webhook-save")).toBe(false);
  });
});

describe("没收到答复", () => {
  test("新密钥可以拿走；重试时主机已不认旧密钥，就用新密钥连接来确认", async () => {
    const { app, fake, says } = await openService({ page: "api" });
    await app.waitFor("id:api-key-change");
    await app.press("id:api-key-change");
    await app.waitFor("id:api-key-draft");
    fake.fail("agent.gateway.patch", new BridgeError("timeout", "no answer"));
    fake.fail("hosts.update", new BridgeError("unavailable", "restarting"));
    // 同一个确认框被立即应答时，测试环境会应答两次。
    app.onDialog(() => new Promise((resolve) => setTimeout(() => resolve("复制新密钥"), 100)));
    await retype({ app }, "id:api-key-draft", NEW_KEY);
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    expect(fake.argsOf("clipboard.write")).toEqual([{ text: NEW_KEY, sensitive: true }]);
    // 主机可能已经只认它，不能换成别的。
    expect(app.shows("id:api-key-random")).toBe(false);
    fake.fail("session.open:nas", new BridgeError("unauthorized", "bad key"));
    await app.press("id:api-key-submit");
    await app.waitFor("id:api-key-done");
    expect(says("没有更换")).toBe(false);
    expect(fake.argsOf("hosts.update").at(-1)).toEqual({ id: "nas", accessKey: NEW_KEY, verify: true });
  });

  test("等待期间不能关掉更换密钥的面板", async () => {
    const { app, fake } = await openService({ page: "api" });
    await app.waitFor("id:api-key-change");
    await app.press("id:api-key-change");
    await app.waitFor("id:api-key-draft");
    const release = fake.hold("agent.gateway.patch");
    await retype({ app }, "id:api-key-draft", NEW_KEY);
    await app.waitUntil(() => fake.argsOf("agent.gateway.patch").length === 1);
    await app.back();
    expect(app.shows("id:api-key-sheet")).toBe(true);
    release();
    await app.waitFor("id:api-key-done");
  });

  test("超时写出主机名，不说成本机服务", async () => {
    const { app, fake, says } = await openService({ page: "api" });
    await app.waitFor("id:api-mcpEnabled");
    fake.fail("agent.gateway.patch", new BridgeError("timeout", "no answer"));
    await app.press("id:api-mcpEnabled");
    await app.waitUntil(() => says("「书房 NAS」没有及时回应，不确定有没有生效。"));
    expect(says("正在连接本机服务")).toBe(false);
  });
});

test("改端口先确认；取消或越界都不写入", async () => {
  const { app, fake } = await openService({ page: "api" });
  let asked = 0;
  app.onDialog(() => {
    asked += 1;
    return "取消";
  });
  await retype({ app }, "id:api-port", "80");
  expect(asked).toBe(0);
  await retype({ app }, "id:api-port", "18000");
  await app.waitUntil(() => asked === 1);
  expect(fake.argsOf("agent.gateway.patch")).toEqual([]);
});

test("保存推送目标只改动过的字段，别处的改动留着", async () => {
  const { app, fake, config } = await openService({ page: "webhooks", config: { [ENDPOINTS_KEY]: JSON.stringify([endpoint]) } });
  await app.waitFor("id:webhook:e1");
  await app.press("id:webhook:e1");
  await app.waitFor("id:webhook-name");
  setConfig(fake, "nas", { [ENDPOINTS_KEY]: JSON.stringify([{ ...endpoint, enabled: false, signSecret: "rotated" }]) });
  await app.clear("id:webhook-name");
  await app.type("id:webhook-name", "新名字");
  await app.press("id:webhook-save");
  await app.waitUntil(() => parseEndpoints(config()[ENDPOINTS_KEY])[0]?.name === "新名字");
  expect(parseEndpoints(config()[ENDPOINTS_KEY])).toEqual([{ ...endpoint, name: "新名字", enabled: false, signSecret: "rotated" }]);
});

const report: DiagnosticsReportDto = {
  generatedAtUnixMs: Date.now(),
  appVersion: "0.9.0",
  platform: "linux",
  agentDataDir: "/data",
  daemonConnected: true,
  checks: [
    { id: "log_dir", target: "/data/logs", level: "ok", detail: "可以写入", hint: "", repair: null },
    { id: "component", target: "yt-dlp", level: "error", detail: "文件损坏", hint: "component_broken", repair: null },
  ],
};

for (const flavor of ["full", "store"] as const) {
  test(`主机诊断里的外部组件：${flavor}`, async () => {
    const { app, says, until } = await openService({
      page: "maintenance",
      before: (host) => {
        host.params.flavor = flavor;
        host.core("nas").respond("agent.diagnostics.run", () => report);
      },
    });
    await app.waitFor("id:maintenance-run");
    await app.press("id:maintenance-run");
    await until("可以写入");
    expect(says("文件损坏")).toBe(flavor === "full");
    // 手机上没有「设置 > 组件」这一页。
    expect(says("设置 >")).toBe(false);
  });
}

test("每个搜索词都能定位到页面上的条目", async () => {
  const shell = await openService({ page: "api", config: { [ENDPOINTS_KEY]: JSON.stringify([endpoint]) } });
  const { app } = shell;
  const seen = new Set([""]);
  for (const { label, focus } of await words(shell)) {
    if (seen.has(focus)) continue;
    seen.add(focus);
    await app.press(label);
    await app.waitFor("id:setting-glow").catch(() => {
      throw new Error(`没有定位到 ${label}`);
    });
    await app.back();
    await app.waitFor(label);
  }
}, 60_000);
