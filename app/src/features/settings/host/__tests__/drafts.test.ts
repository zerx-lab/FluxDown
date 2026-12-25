// 还没保存的输入：属于哪台主机、什么时候写入、写不进去时怎样说明。
import { expect, test } from "nsh/test";
import { openHost, retype } from "./harness";

const RETENTION = "completed_record_retention_days";
const PROXY = { proxy_mode: "manual", proxy_host: "10.0.0.2", proxy_port: "1080" };

/** 先按下换主机，等 `finish` 才连上，中间可以继续操作旧主机的页面。 */
async function startSwitch(shell: Awaited<ReturnType<typeof openHost>>, page: string): Promise<() => Promise<void>> {
  const { app, fake } = shell;
  await app.back();
  const release = fake.hold("session.open");
  await app.press("换到本机");
  await app.press(`打开 ${page}`);
  return async () => {
    const opened = fake.sessions("local");
    release();
    await app.waitUntil(() => fake.sessions("local") > opened);
  };
}

test("记录保留选「自定义」只展开输入框；填好并确认后才写入", async () => {
  const shell = await openHost({ page: "download", hostId: "nas", config: { [RETENTION]: "0" } });
  const { app, says, config } = shell;
  const asked: string[] = [];
  let answer = "取消";
  app.onDialog((dialog) => {
    asked.push(`${dialog.title}`);
    return answer;
  });
  await app.press(`id:preset-${RETENTION}`);
  await app.press("自定义");
  await app.waitFor(`id:setting-${RETENTION}`);
  expect(asked).toEqual([]);
  expect(config()[RETENTION]).toBe("0");

  await retype(shell, `id:setting-${RETENTION}`, "14");
  await app.waitUntil(() => asked.length === 1);
  expect(asked[0]).toContain("只保留 14 天");
  expect(asked[0]).toContain("书房 NAS");
  expect(config()[RETENTION]).toBe("0");

  answer = "缩短保留期";
  await retype(shell, `id:setting-${RETENTION}`, "14");
  await app.waitUntil(() => config()[RETENTION] === "14");
  expect(says("没有保存")).toBe(false);
});

test("记录保留：缩短先确认，延长直接写入", async () => {
  const { app, config } = await openHost({ page: "download", config: { [RETENTION]: "7" } });
  let asked = 0;
  app.onDialog(() => {
    asked += 1;
    return "取消";
  });
  await app.press(`id:preset-${RETENTION}`);
  await app.press("1 天后");
  await app.waitUntil(() => asked === 1);
  expect(config()[RETENTION]).toBe("7");
  await app.press(`id:preset-${RETENTION}`);
  await app.press("30 天后");
  await app.waitUntil(() => config()[RETENTION] === "30");
  expect(asked).toBe(1);
});

test("改选常用值时丢掉没提交的自定义输入", async () => {
  const { app, config } = await openHost({ page: "download", config: { default_segments: "12" } });
  await app.waitFor("id:setting-default_segments");
  await app.clear("id:setting-default_segments");
  await app.type("id:setting-default_segments", "25");
  await app.press("id:preset-default_segments");
  await app.press("8");
  await app.waitUntil(() => config().default_segments === "8");
  await app.back();
  await app.waitFor("打开 download");
  expect(config().default_segments).toBe("8");
});

test("后台换主机：输入一半的代理设置存到原来那台，新主机不变", async () => {
  const shell = await openHost({ page: "network", hostId: "nas", config: PROXY });
  const { app, fake, config } = shell;
  const finish = await startSwitch(shell, "network");
  await app.waitFor("id:setting-proxy_host");
  await app.clear("id:setting-proxy_host");
  await app.type("id:setting-proxy_host", "10.0.0.9");
  await finish();
  await app.waitUntil(() => config().proxy_host === "10.0.0.9");
  expect(fake.core("local").snapshot.daemon.config.values.proxy_host ?? "").toBe("");
});

test("后台换主机：网站账号面板先问，同意后关闭，密码不会存到新主机", async () => {
  const shell = await openHost({ page: "network", hostId: "nas", config: PROXY });
  const { app, fake } = shell;
  const saved: string[] = [];
  for (const id of ["nas", "local"]) {
    fake.core(id).respond("daemon.siteAuth.list", () => []);
    fake.core(id).respond("daemon.siteAuth.save", () => {
      saved.push(id);
      return { ok: true };
    });
  }
  const finish = await startSwitch(shell, "network");
  await app.press("id:open-site-credentials");
  await app.waitFor("id:site-auth-add");
  await app.press("id:site-auth-add");
  await app.waitFor("id:site-auth-password");
  await app.type("id:site-auth-site", "example.com");
  await app.type("id:site-auth-user", "me");
  await app.type("id:site-auth-password", "hunter2");
  const asked: string[] = [];
  app.onDialog((dialog) => {
    asked.push(dialog.message ?? "");
    return "切换";
  });
  await finish();
  await app.waitUntil(() => !app.shows("id:site-auth-password"));
  expect(asked).toEqual(["已连上「本机」。现在切换会丢掉「添加凭据」里没保存的内容。"]);
  expect(saved).toEqual([]);
});

test("换主机后重新读取系统代理与已学习的服务器策略", async () => {
  const shell = await openHost({ page: "download", hostId: "nas" });
  const { app, fake, says } = shell;
  fake.core("nas").respond("daemon.config.connPolicy", () => ({ domainCount: 7 }));
  fake.core("local").respond("daemon.config.connPolicy", () => ({ domainCount: 0 }));
  const finish = await startSwitch(shell, "download");
  await app.waitUntil(() => says("7"));
  await finish();
  await app.waitUntil(() => says("暂无记录"));
});

test("转屏保留输入一半的内容，不写入", async () => {
  const { app, config } = await openHost({
    page: "network",
    config: PROXY,
    screen: { width: 390, height: 844 },
  });
  await app.waitFor("id:setting-proxy_host");
  await app.clear("id:setting-proxy_host");
  await app.type("id:setting-proxy_host", "10.0");
  await app.setViewport(844, 390);
  await app.waitFor("id:setting-proxy_host");
  expect(config().proxy_host).toBe("10.0.0.2");
  await app.submit("id:setting-proxy_host");
  await app.waitUntil(() => config().proxy_host === "10.0");
});

test("填错后返回：不写入，并说明哪一项、为什么", async () => {
  const { app, says, config } = await openHost({ page: "network", config: PROXY });
  await app.waitFor("id:setting-proxy_port");
  await app.clear("id:setting-proxy_port");
  await app.type("id:setting-proxy_port", "70000");
  await app.back();
  await app.waitUntil(() => says("「端口」没有保存"));
  expect(says("应在 1 到 65535 之间")).toBe(true);
  expect(config().proxy_port).toBe("1080");
});
