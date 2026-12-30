import { expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import type { CustomCategoryDto } from "../../../../shared/protocol";
import type { ProxyRule } from "../../../../shared/settings";
import { openHost, retype, rule, setConfig, setPreferences } from "./harness";

test("数值越界或空着时说明原因、不写入；改对后写入", async () => {
  const shell = await openHost({ page: "tasks" });
  const { app, says, config } = shell;
  await retype(shell, "id:setting-max_concurrent_tasks", "5000");
  await app.waitUntil(() => says("应在 1 到 1024 之间"));
  await retype(shell, "id:setting-max_concurrent_tasks", "");
  await app.waitUntil(() => says("请填写数字"));
  expect(config().max_concurrent_tasks).toBe("5");
  await retype(shell, "id:setting-max_concurrent_tasks", "8");
  await app.waitUntil(() => config().max_concurrent_tasks === "8");
  expect(says("没有保存")).toBe(false);
});

test("线程数可以直接选 1（#1384）", async () => {
  const { app, says, config } = await openHost({ page: "speed" });
  await app.press("id:preset-default_segments");
  await app.waitUntil(() => says("适合不允许多连接的服务器"));
  await app.press("1");
  await app.waitUntil(() => config().default_segments === "1");
});

test("视频格式可以改（#1371）", async () => {
  const { app, says, config } = await openHost({ page: "tasks" });
  await app.press("id:setting-media_output_container");
  await app.waitUntil(() => says("这台设备上没有，会改存为 MP4"));
  await app.press("原始格式（不转换，如保留 .ts）");
  await app.waitUntil(() => config().media_output_container === "original");
});

test("代理密码不出现在界面上，可以替换与清除", async () => {
  const shell = await openHost({
    page: "proxyServer",
    config: { proxy_mode: "manual", proxy_host: "10.0.0.2", proxy_port: "1080", proxy_password: "hunter2" },
  });
  const { app, says, config } = shell;
  await app.waitFor("id:setting-proxy_password");
  expect(says("hunter2")).toBe(false);
  await retype(shell, "id:setting-proxy_password", "fresh");
  await app.waitUntil(() => config().proxy_password === "fresh");
  expect(says("fresh")).toBe(false);
  await app.press("id:clear-proxy_password");
  await app.waitUntil(() => config().proxy_password === "");
});

test("代理端口与地址不合法时不写入", async () => {
  const shell = await openHost({ page: "proxyServer", config: { proxy_mode: "manual", proxy_port: "1080" } });
  const { app, says, config } = shell;
  await retype(shell, "id:setting-proxy_port", "70000");
  await app.waitUntil(() => says("应在 1 到 65535 之间"));
  await retype(shell, "id:setting-proxy_host", "http://10.0.0.2");
  await app.waitUntil(() => says("只填地址"));
  expect(config().proxy_port).toBe("1080");
  expect(config().proxy_host ?? "").toBe("");
});

test("系统代理与多网卡只在 NAS 上出现", async () => {
  const local = await openHost({ page: "proxy" });
  await local.app.press("id:setting-proxy_mode");
  await local.app.waitUntil(() => local.says("自定义代理服务器"));
  expect(local.says("从系统设置读取")).toBe(false);
  const localBoost = await openHost({ page: "boost" });
  await localBoost.app.waitFor("id:setting-cdn_multi_enabled");
  expect(localBoost.app.shows("id:setting-multi_nic_enabled")).toBe(false);

  const nas = await openHost({ page: "proxy", hostId: "nas" });
  await nas.app.press("id:setting-proxy_mode");
  await nas.app.waitUntil(() => nas.says("从系统设置读取"));
  const nasBoost = await openHost({ page: "boost", hostId: "nas" });
  await nasBoost.app.waitFor("id:setting-multi_nic_enabled");
});

test("引擎判定正则无效时写在字段旁，不写入", async () => {
  const { app, fake, says, config } = await openHost({ page: "proxyRules" });
  fake.core().respond("daemon.config.proxyRoute", () => ({
    issues: [{ index: 0, field: "pattern", code: "invalidRegex", detail: "unclosed group" }],
    matched: null,
    reason: "",
    endpoint: "",
  }));
  await app.waitFor("id:proxy-rule-add");
  await app.press("id:proxy-rule-add");
  await app.waitFor("id:rule-pattern");
  await app.type("id:rule-pattern", "(");
  await app.press("id:editor-save");
  await app.waitUntil(() => says("unclosed group"));
  expect(config().proxy_rules ?? "").toBe("");
});

test("编辑途中规则在别处改过：不覆盖，并说明", async () => {
  const { app, fake, says, config } = await openHost({
    page: "proxyRules",
    config: { proxy_rules: JSON.stringify([rule({ id: "a" }), rule({ id: "b" })]) },
  });
  fake.core().respond("daemon.config.proxyRoute", () => ({ issues: [], matched: null, reason: "", endpoint: "" }));
  await app.waitFor("id:proxy-rule-a");
  await app.press("id:proxy-rule-a");
  await app.waitFor("id:rule-name");
  await app.type("id:rule-name", "我的");
  const elsewhere = JSON.stringify([rule({ id: "a", name: "别处" }), rule({ id: "b" }), rule({ id: "c" })]);
  setConfig(fake, "local", { proxy_rules: elsewhere });
  await app.press("id:editor-save");
  await app.waitUntil(() => says("这条规则已在别处修改或删除"));
  expect(config().proxy_rules).toBe(elsewhere);
});

test("开关一条规则时保留别处新增的规则", async () => {
  const { app, fake, config } = await openHost({
    page: "proxyRules",
    config: { proxy_rules: JSON.stringify([rule({ id: "a" })]) },
  });
  await app.waitFor("id:proxy-rule-switch-a");
  setConfig(fake, "local", { proxy_rules: JSON.stringify([rule({ id: "a" }), rule({ id: "c" })]) });
  await app.press("id:proxy-rule-switch-a");
  const rules = () => JSON.parse(config().proxy_rules ?? "[]") as ProxyRule[];
  await app.waitUntil(() => rules()[0]?.enabled === false);
  expect(rules().map(({ id }) => id)).toEqual(["a", "c"]);
});

test("分类：非法正则不写入；保存时保留别处新增的分类", async () => {
  const { app, fake, says, preferences } = await openHost({ page: "categories" });
  await app.waitFor("id:category-add");
  await app.press("id:category-add");
  await app.waitFor("id:category-name");
  await app.type("id:category-name", "电子书");
  await app.press("正则");
  await app.waitFor("id:category-regex");
  await app.type("id:category-regex", "(epub");
  await app.press("id:editor-save");
  await app.waitUntil(() => says("正则表达式无效"));
  expect(preferences().custom_categories).toBe(undefined);

  const other = { id: "elsewhere", name: "别处", matchMode: "extension", extensions: ["foo"], position: 0, visible: true };
  setPreferences(fake, "local", { custom_categories: [other] });
  await app.clear("id:category-regex");
  await app.type("id:category-regex", "\\.(epub|mobi)$");
  await app.press("id:editor-save");
  const list = () => (preferences().custom_categories ?? []) as unknown as CustomCategoryDto[];
  await app.waitUntil(() => list().length === 2);
  expect(list().map(({ name }) => name)).toEqual(["别处", "电子书"]);
  expect(list()[1]?.regexPattern).toBe("\\.(epub|mobi)$");
});

test("存储卡（#1334）：插着时说明速度限制，拔出后说明下载会失败；NAS 不检查手机目录", async () => {
  const card = { default_save_dir: "/storage/1281-D69C/Movies" };
  const slow = await openHost({
    page: "files",
    config: card,
    directory: { writable: true, needsAccess: false, removable: true, freeBytes: 1024 ** 3 },
  });
  await slow.app.waitUntil(() => slow.says("速度受存储卡写入能力限制"));
  // 卡没有挂载时，外壳以 `unavailable` 失败，不返回结果。
  const gone = await openHost({ page: "files", config: card, directory: new BridgeError("unavailable", "storage is not mounted") });
  await gone.app.waitUntil(() => gone.says("找不到存储卡"));
  await gone.app.press("改用其他目录");
  await gone.app.waitFor("id:folder-sheet");
  await gone.app.back();
  // 插回后回到这一页，提示消失。
  gone.fake.heal("files.checkDirectory");
  await gone.app.back();
  await gone.app.press("打开 files");
  await gone.app.waitFor("id:setting-default_save_dir");
  await gone.app.waitUntil(() => !gone.says("找不到存储卡"));

  const locked = await openHost({
    page: "files",
    config: card,
    directory: { writable: false, needsAccess: false, removable: true, freeBytes: 1024 ** 3 },
  });
  await locked.app.waitUntil(() => locked.says("这个目录现在不能保存文件"));
  expect(locked.says("找不到存储卡")).toBe(false);

  const slowDisk = await openHost({ page: "files", config: card, directory: new BridgeError("timeout", "no response") });
  await slowDisk.app.waitFor("id:setting-default_save_dir");
  await slowDisk.app.waitUntil(() => slowDisk.fake.argsOf("files.checkDirectory").length > 0);
  expect(slowDisk.says("找不到存储卡")).toBe(false);
  const nas = await openHost({ page: "files", hostId: "nas" });
  await nas.app.waitFor("id:setting-default_save_dir");
  expect(nas.fake.argsOf("files.checkDirectory")).toHaveLength(0);
});

test("一条站点 User-Agent 规则：必填项空着不写入，补全后写入", async () => {
  const { app, says, config } = await openHost({ page: "siteUa" });
  await app.waitFor("id:site-agent-add");
  await app.press("id:site-agent-add");
  await app.waitFor("id:site-agent-domain");
  await app.type("id:site-agent-domain", "example.com");
  await app.press("id:editor-save");
  await app.waitUntil(() => says("请填写这一项"));
  expect(config().site_user_agent_rules ?? "").toBe("");
  await app.type("id:site-agent-value", "Test/1.0");
  await app.press("id:editor-save");
  await app.waitUntil(() => (config().site_user_agent_rules ?? "") !== "");
  expect(JSON.parse(config().site_user_agent_rules ?? "[]")).toEqual([
    { domain: "example.com", includeSubdomains: true, userAgent: "Test/1.0" },
  ]);
});

test("代理端口改完直接点测试：测的是框里的新值", async () => {
  const { app, fake } = await openHost({
    page: "proxyServer",
    config: { proxy_mode: "manual", proxy_host: "10.0.0.2", proxy_port: "1080" },
  });
  fake.core().respond("daemon.config.proxyTest", () => ({ latencyMs: 12 }));
  await app.waitFor("id:setting-proxy_port");
  await app.clear("id:setting-proxy_port");
  await app.type("id:setting-proxy_port", "7891");
  await app.press("id:proxy-test");
  await app.waitUntil(() => fake.argsOf("daemon.config.proxyTest").length === 1);
  expect(fake.argsOf("daemon.config.proxyTest")[0]).toMatchObject({ port: "7891" });
});

test("添加已经存过的网站凭据：先确认替换，取消就不写入", async () => {
  const { app, fake } = await openHost({ page: "siteAuth" });
  const saved = { site: "https://example.com", user: "old" };
  fake.core().respond("daemon.siteAuth.list", () => [saved]);
  fake.core().respond("daemon.siteAuth.get", () => ({ ...saved, pass: "secret" }));
  fake.core().respond("daemon.siteAuth.save", () => saved);
  let answer = "取消";
  const asked: string[] = [];
  app.onDialog((dialog) => {
    asked.push(dialog.title ?? "");
    return answer;
  });
  await app.press("id:site-auth-add");
  await app.waitFor("id:site-auth-password");
  await app.type("id:site-auth-site", "example.com");
  await app.type("id:site-auth-user", "me");
  await app.type("id:site-auth-password", "hunter2");
  await app.press("id:editor-save");
  await app.waitUntil(() => asked.length === 1);
  expect(asked[0]).toContain("https://example.com");
  expect(fake.argsOf("daemon.siteAuth.save")).toHaveLength(0);

  answer = "替换";
  await app.press("id:editor-save");
  await app.waitUntil(() => fake.argsOf("daemon.siteAuth.save").length === 1);
});

test("站点请求头里的登录信息：列表与重开的面板都不露出，遮着保存不改动它", async () => {
  const origin = "https://files.example.net";
  const row = `id:site-headers-${origin}`;
  const shell = await openHost({
    page: "siteHeaders",
    config: {
      site_request_headers: JSON.stringify([
        { origin, headers: { Referer: "https://old.example/", "X-Auth-Token": "hunter2", "X-Trace": "a: b" } },
        { origin: "https://plain.example", headers: { "X-Trace": "visible" } },
      ]),
    },
  });
  const { app, says, config } = shell;
  const exposed = (text: string) => (JSON.stringify(app.accessibility()) + app.texts().join("\n")).includes(text);
  const stored = () => JSON.parse(config().site_request_headers ?? "[]")[0].headers;

  await app.waitFor(row);
  expect(says("X-Auth-Token")).toBe(true);
  expect(exposed("hunter2")).toBe(false);

  // 遮着只改来源页，其余请求头原样保留。
  await app.press(row);
  await app.waitFor("label:其他请求头, 含有登录信息，已隐藏");
  expect(app.shows("id:site-headers-extra")).toBe(false);
  expect(exposed("hunter2")).toBe(false);
  await retype(shell, "id:site-headers-referer", "https://new.example/");
  await app.press("id:editor-save");
  await app.waitUntil(() => stored().Referer === "https://new.example/");
  expect(stored()).toEqual({ Referer: "https://new.example/", "X-Auth-Token": "hunter2", "X-Trace": "a: b" });
  await app.waitUntil(() => !app.shows("id:editor-save"));

  // 按下显示才能改；保存后重开又遮住。
  await app.press(row);
  await app.press("role:button[显示内容 其他请求头]");
  expect(app.value("id:site-headers-extra")).toBe("X-Auth-Token: hunter2\nX-Trace: a: b");
  await app.clear("id:site-headers-extra");
  await app.type("id:site-headers-extra", "X-Auth-Token: hunter3");
  await app.press("id:editor-save");
  await app.waitUntil(() => stored()["X-Auth-Token"] === "hunter3");
  await app.waitUntil(() => !app.shows("id:editor-save"));
  await app.press(row);
  await app.waitFor("label:其他请求头, 含有登录信息，已隐藏");
  expect(exposed("hunter3")).toBe(false);
});

test("站点请求头：没有登录信息的直接显示，正在写的登录信息不会中途被遮住", async () => {
  const origin = "https://plain.example";
  const { app } = await openHost({
    page: "siteHeaders",
    config: { site_request_headers: JSON.stringify([{ origin, headers: { "X-Trace": "visible" } }]) },
  });
  await app.waitFor(`id:site-headers-${origin}`);
  await app.press(`id:site-headers-${origin}`);
  await app.waitFor("id:site-headers-extra");
  expect(app.value("id:site-headers-extra")).toBe("X-Trace: visible");
  await app.clear("id:site-headers-extra");
  await app.type("id:site-headers-extra", "X-Auth-Token: typing");
  expect(app.value("id:site-headers-extra")).toBe("X-Auth-Token: typing");
});

test("旧主机不认识的设置不出现；存着这个键的主机照常显示", async () => {
  const container = "id:setting-media_output_container";
  const old = await openHost({ page: "tasks", hostId: "nas", protocolVersion: 32 });
  await old.app.waitFor("id:setting-use_server_time");
  expect(old.app.shows(container)).toBe(false);
  expect(old.app.shows("id:setting-hash_after_download")).toBe(true);

  const stored = await openHost({
    page: "tasks",
    hostId: "nas",
    protocolVersion: 32,
    config: { media_output_container: "mkv" },
  });
  await stored.app.waitFor(container);

  const agents = await openHost({ page: "sites", hostId: "nas", protocolVersion: 30 });
  await agents.app.waitFor("id:global-agent");
  expect(agents.app.shows("id:settings-siteUa")).toBe(false);
  expect(agents.app.shows("id:settings-siteHeaders")).toBe(false);
});
