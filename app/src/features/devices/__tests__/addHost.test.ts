import { describe, expect, test } from "nsh/test";
import { BridgeError, type HostCalls } from "../../../bridge";
import type { FakeHost } from "../../../bridge/fake/host";
import type { Shell } from "../../../shell/__tests__/harness";
import { KEY, openDevices, type OpenOptions, setAgent } from "./harness";

const TIMEOUT = new BridgeError("timeout", "connect timed out");
const REFUSED = new BridgeError("unauthorized", "access key rejected (HTTP 401)");

const added = (fake: FakeHost) => fake.argsOf<HostCalls["hosts.add"]["args"]>("hosts.add");
const browsing = (fake: FakeHost) => fake.argsOf<{ enabled: boolean }>("agent.link.discovery.set").map(({ enabled }) => enabled);

/** 打开面板并选「管理电脑或 NAS」。 */
async function openForm(options?: OpenOptions): Promise<Shell> {
  const shell = await openDevices(options);
  await shell.app.press("打开添加");
  await shell.app.press("id:add-purpose-manage");
  await shell.app.waitFor("id:add-host-address");
  return shell;
}

async function connect({ app }: Shell, address: string): Promise<void> {
  await app.type("id:add-host-address", address);
  await app.type("id:add-host-key", KEY);
  await app.press("id:add-host-connect");
}

/** 填好密钥并连接，不等结果就关掉面板。返回的函数让这次连接有结果。 */
async function connectAndClose({ app, fake }: Shell): Promise<() => void> {
  await app.type("id:add-host-key", KEY);
  const release = fake.hold("hosts.add");
  await app.press("id:add-host-connect");
  await app.back();
  await app.waitFor("id:add-host-sheet", { state: "gone" });
  return release;
}

/** 密钥出现在界面文字、本机偏好或日志里都算泄露。 */
function leaks({ app, fake }: Shell): boolean {
  const kept = JSON.stringify([fake.argsOf("prefs.set"), fake.argsOf("log.write")]);
  return kept.includes(KEY) || app.texts().some((text) => text.includes(KEY));
}

describe("添加主机", () => {
  test("先问目的；连上才保存，端口与路径前缀保留，随后可以切换过去（#1296）", async () => {
    const shell = await openForm({ hosts: [] });
    const { app, fake, until } = shell;
    await app.type("id:add-host-address", "https://nas.example.com/fluxdown/");
    await until("将连接 https://nas.example.com:443/fluxdown");
    await app.type("id:add-host-key", KEY);
    expect(leaks(shell)).toBe(false);
    await app.press("id:add-host-connect");
    await until("已添加「nas.example.com」");
    expect(added(fake)).toEqual([{ name: "nas.example.com", endpoint: "https://nas.example.com:443/fluxdown", accessKey: KEY }]);

    await app.press("id:add-host-switch");
    await app.waitFor("id:add-host-sheet", { state: "gone" });
    expect(fake.argsOf("hosts.setCurrent")).toEqual([{ id: "host-1" }]);
    expect(leaks(shell)).toBe(false);
  });

  test("密钥默认遮住，按下才显示", async () => {
    const { app } = await openForm();
    await app.type("id:add-host-key", KEY);
    expect(app.shows("role:button[显示内容]")).toBe(true);
    await app.press("role:button[显示内容]");
    expect(app.shows("role:button[隐藏内容]")).toBe(true);
  });

  const failures = [
    { code: "unauthorized", says: "访问密钥无效，请检查后重试。" },
    { code: "unavailable", says: "连不上这个地址" },
    { code: "timeout", says: "连不上这个地址" },
    { code: "protocolIncompatible", says: "这台主机与应用的版本不同" },
  ];
  for (const { code, says } of failures) {
    test(`没有连上（${code}）：说明原因，填过的内容还在`, async () => {
      const shell = await openForm();
      const { app, fake, until } = shell;
      fake.fail("hosts.add", new BridgeError(code, "handshake failed"));
      await connect(shell, "192.168.1.9");
      await until(says);
      expect(app.value("id:add-host-address")).toBe("192.168.1.9");
      expect(app.enabled("id:add-host-connect")).toBe(true);
      expect(leaks(shell)).toBe(false);
    });
  }

  test("等待时关掉面板：没连上就提示名称与原因，重新编辑带回填过的内容；连上了也说一声", async () => {
    const shell = await openForm();
    const { app, fake, until } = shell;
    await app.type("id:add-host-address", "192.168.1.9:8080");
    await app.type("id:add-host-name", "机柜");
    fake.fail("hosts.add", TIMEOUT);
    const fail = await connectAndClose(shell);
    fail();
    await until("「机柜」没有添加成功。连接超时，请检查地址以及主机是否在线。");
    await app.press("role:button[重新编辑]");
    await app.waitFor("id:add-host-address");
    expect(app.value("id:add-host-address")).toBe("192.168.1.9:8080");
    expect(app.value("id:add-host-name")).toBe("机柜");
    expect(app.value("id:add-host-key")).toBe("");

    const finish = await connectAndClose(shell);
    finish();
    await until("已添加「机柜」");
    expect(added(fake).map(({ endpoint }) => endpoint)).toEqual(["http://192.168.1.9:8080", "http://192.168.1.9:8080"]);
    expect(leaks(shell)).toBe(false);
  });

  test("从提示条切换到刚添加的主机：没换成功也会说明", async () => {
    const shell = await openForm();
    const { app, fake, until } = shell;
    await app.type("id:add-host-address", "192.168.1.9");
    fake.fail("session.open:host-3", new BridgeError("unavailable", "connect ECONNREFUSED", { retryable: true }), Infinity);
    const finish = await connectAndClose(shell);
    finish();
    await until("已添加「192.168.1.9」");
    await app.press("role:button[切换主机]");
    await until("无法连接「192.168.1.9」");
  });

  describe("等待时关掉又打开", () => {
    /** 192.168.1.9 还在连接时重新打开面板，不再问目的。返回的函数让这次连接有结果。 */
    async function reopen(failure?: BridgeError): Promise<{ shell: Shell; release: () => void }> {
      const shell = await openForm();
      const { app, fake } = shell;
      await app.type("id:add-host-address", "192.168.1.9");
      if (failure !== undefined) fake.fail("hosts.add", failure);
      const release = await connectAndClose(shell);
      await app.press("打开添加");
      await app.waitFor("id:add-host-address");
      expect(app.value("id:add-host-address")).toBe("192.168.1.9");
      expect(app.enabled("id:add-host-connect")).toBe(false);
      return { shell, release };
    }

    test("看到的还是那一次，结果写在面板里", async () => {
      const { shell, release } = await reopen();
      release();
      await shell.app.waitFor("id:add-host-switch");
      expect(added(shell.fake)).toHaveLength(1);
    });

    test("地址填错可以马上改，不用等前一次；它没连上仍会说明，重新编辑带回它的内容", async () => {
      const { shell, release } = await reopen();
      const { app, fake, until } = shell;
      // 只有前一次还卡着，之后的连接照常。
      fake.hold("hosts.add")();
      await app.clear("id:add-host-address");
      await connect(shell, "192.168.1.19");
      await until("已添加「192.168.1.19」");
      await app.press("id:add-host-done");
      await app.waitFor("id:add-host-sheet", { state: "gone" });
      fake.fail("hosts.add", TIMEOUT);
      release();
      await until("「192.168.1.9」没有添加成功。");
      await app.press("role:button[重新编辑]");
      await app.waitFor("id:add-host-address");
      expect(app.value("id:add-host-address")).toBe("192.168.1.9");
      expect(app.value("id:add-host-name")).toBe("");
    });

    test("密钥填错可以马上换：同一地址的前一次没连上，由这一次来说", async () => {
      const { shell, release } = await reopen(REFUSED);
      const { app, fake, until, says } = shell;
      await app.type("id:add-host-key", KEY);
      await app.press("id:add-host-connect");
      expect(added(fake)).toHaveLength(1);
      release();
      await until("已添加「192.168.1.9」");
      expect(added(fake)).toHaveLength(2);
      await app.press("id:add-host-done");
      await app.waitFor("id:add-host-sheet", { state: "gone" });
      await app.wait(500);
      expect(says("没有添加成功") || says("已添加")).toBe(false);
    });

    test("改了地址又关掉：再打开是改过的内容，不是还在连接的那一次", async () => {
      const { shell, release } = await reopen(TIMEOUT);
      const { app, until, says } = shell;
      await app.clear("id:add-host-address");
      await app.type("id:add-host-address", "192.168.1.19");
      await app.back();
      await app.waitFor("id:add-host-sheet", { state: "gone" });
      await app.press("打开添加");
      await app.press("id:add-purpose-manage");
      await app.waitFor("id:add-host-address");
      expect(app.value("id:add-host-address")).toBe("192.168.1.19");
      release();
      await app.wait(500);
      expect(says("连不上这个地址")).toBe(false);
      await app.back();
      await until("「192.168.1.9」没有添加成功。");
      await app.press("role:button[重新编辑]");
      await app.waitFor("id:add-host-address");
      expect(app.value("id:add-host-address")).toBe("192.168.1.19");
    });

    test("同一地址又连一次：前一次连上了就用它，不会添加两次", async () => {
      const { shell, release } = await reopen();
      const { app, fake } = shell;
      await app.type("id:add-host-key", KEY);
      await app.press("id:add-host-connect");
      expect(added(fake)).toHaveLength(1);
      release();
      await app.waitFor("id:add-host-switch");
      expect(added(fake)).toHaveLength(1);
    });
  });

  test("版本不同：先保存再去更新那台主机", async () => {
    const shell = await openForm();
    const { app, fake, until } = shell;
    fake.updates.mismatch("host-3", { hostVersion: "0.8.0", hostIsNewer: false });
    fake.fail("hosts.add", new BridgeError("protocolIncompatible", "protocol 8 != 9"));
    await connect(shell, "192.168.1.9");
    await app.press("保存并查看更新");
    await until("这台主机比应用旧");
    await app.waitFor("role:button[更新主机]");
    expect(added(fake).map(({ verify }) => verify)).toEqual([undefined, false]);
  });

  test("地址写错只提示，不发起连接", async () => {
    const shell = await openForm();
    await connect(shell, "192.168.1.9:99999");
    await shell.until("请输入有效地址");
    expect(added(shell.fake)).toEqual([]);
  });

  test("地址已经保存过：指向那台主机，不重复添加", async () => {
    const shell = await openForm();
    const { app, fake, until } = shell;
    await app.type("id:add-host-address", "http://192.168.1.20:17800/");
    await until("这个地址已经保存为「书房 NAS」");
    expect(app.enabled("id:add-host-connect")).toBe(false);
    await app.press("role:button[管理「书房 NAS」]");
    await app.waitFor("id:host-status");
    expect(added(fake)).toEqual([]);
  });

  test("没填完就关掉：下次打开地址还在，密钥不留", async () => {
    const shell = await openForm();
    const { app } = shell;
    await app.type("id:add-host-address", "10.0.0.8");
    await app.type("id:add-host-key", KEY);
    await app.back();
    await app.waitFor("id:add-host-sheet", { state: "gone" });
    await app.press("打开添加");
    await app.press("id:add-purpose-manage");
    await app.waitFor("id:add-host-address");
    expect(app.value("id:add-host-address")).toBe("10.0.0.8");
    expect(app.value("id:add-host-key")).toBe("");
    expect(leaks(shell)).toBe(false);
  });

  test("选「与另一台设备配对」交给配对面板", async () => {
    const { app } = await openDevices();
    await app.press("打开添加");
    await app.press("id:add-purpose-pair");
    await app.waitFor("id:add-host-sheet", { state: "gone" });
    await app.waitFor("id:pairing-address");
  });
});

describe("自动发现", () => {
  const peers = [
    { name: "书房电脑", platform: "windows", host: "192.168.1.50", port: 17800, source: "mdns" },
    { name: "机柜", platform: "linux", host: "fe80::1", port: 17800, source: "mdns" },
  ];

  test("点选后填好地址与名称；IPv6 带方括号", async () => {
    const shell = await openForm({ before: (fake) => setAgent(fake.core(), { linkDiscovered: peers }) });
    const { app, fake, until } = shell;
    await app.press("id:add-host-found:[fe80::1]:17800");
    expect(app.value("id:add-host-address")).toBe("[fe80::1]:17800");
    await app.type("id:add-host-key", KEY);
    await app.press("id:add-host-connect");
    await until("已添加「机柜」");
    expect(added(fake)[0]?.endpoint).toBe("http://[fe80::1]:17800");
  });

  test("只在表单看得见时查找：关闭面板、退到后台都停，回来再开始（#1120）", async () => {
    const { app, fake } = await openForm();
    await app.waitUntil(() => browsing(fake).length === 1);
    fake.emit("lifecycle", { visible: false });
    await app.waitUntil(() => browsing(fake).length === 2);
    await app.waitUntil(() => fake.argsOf("lan.browse.stop").length === 1);
    fake.emit("lifecycle", { visible: true });
    await app.waitUntil(() => browsing(fake).length === 3);
    await app.back();
    await app.waitUntil(() => fake.argsOf("lan.browse.stop").length === 2);
    expect(browsing(fake)).toEqual([true, false, true, false]);
  });

  test("iOS 由外壳查找，关闭面板就停", async () => {
    const { app, fake } = await openForm({ params: { platform: "ios" }, open: { platform: "ios" } });
    await app.waitFor("id:add-host-found:192.168.1.20:17800");
    await app.back();
    await app.waitUntil(() => fake.argsOf("lan.browse.stop").length === 1);
    expect(browsing(fake)).toEqual([]);
  });

  test("没有局域网权限：说明并给出设置入口，手动填写仍可用（#143）", async () => {
    const { app, fake, until } = await openForm({
      before: (host) => {
        host.handlers["permission.status"] = async () => ({ state: "denied" });
      },
    });
    await until("没有局域网权限");
    await app.press("打开系统设置");
    expect(fake.argsOf("system.openSettings")).toEqual([{ page: "app" }]);
    expect(app.shows("id:add-host-address")).toBe(true);
    expect(browsing(fake)).toEqual([]);
  });

  test("一直没有找到时给出排查办法", async () => {
    const { app, says } = await openForm({ before: (fake) => setAgent(fake.core(), { linkDiscovered: [] }) });
    expect(says("还没有找到")).toBe(false);
    await app.clock?.runFor(9_000);
    expect(says("还没有找到")).toBe(true);
  });
});
