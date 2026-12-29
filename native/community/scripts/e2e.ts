#!/usr/bin/env bun
// 本机联调：真实的 fluxcloud-server（SQLite），两个账号各有一套真实的 fluxdown-agent 与 fluxdownd，
// 脚本经 `/rpc` 操作，与客户端走同一条路。
// 用法：bun native/community/scripts/e2e.ts
// 服务端缺省用同级目录 FluxCloud 编译好的 debug 程序，可用 FLUXCLOUD_SERVER 指定；
// KEEP=1 保留日志与数据目录。

import { Database } from "bun:sqlite";
import { once } from "node:events";
import { existsSync } from "node:fs";
import { copyFile, mkdir, mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { networkInterfaces, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import type { Subprocess } from "bun";
import { MIN_PROTOCOL_VERSION, PROTOCOL_VERSION } from "../../../web/src/lib/rpc/protocol";

const root = resolve(import.meta.dir, "..");
const repo = resolve(root, "../..");
const cloudDir = resolve(root, "../../../FluxCloud/server");
const serverBin = process.env.FLUXCLOUD_SERVER ?? join(cloudDir, "target/debug/fluxcloud-server");
const PORT = 18740;
const ORIGIN_PORT = 18741;
const PUBLIC_ORIGIN = "http://origin.fluxdown-e2e.example";
const SIZE = 120 * 1024 * 1024;
/** 源站对每台设备的总限速：帮手因此有用。 */
const ORIGIN_RATE = 1_500_000;
/** 用户设置的上传上限。下载要跨过一次续票。 */
const UPLOAD_RATE = 2_000_000;
const TICKET_SECS = 30;

const address = Object.entries(networkInterfaces())
  .flatMap(([name, list]) => (list ?? []).map((item) => ({ name, ...item })))
  .find((item) => item.family === "IPv4" && !item.internal && /^(en|eth|wl)/.test(item.name))?.address;
if (!address) throw new Error("没有可用的局域网地址");
const base = `http://${address}:${PORT}`;
const dir = await mkdtemp(join(tmpdir(), "fluxdown-community-"));
const children: Subprocess[] = [];
const secret = () => Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64");
const secrets = { jwt: secret(), ticket: secret(), policy: secret(), admin: secret() };

async function* lines(stream: ReadableStream<Uint8Array>) {
  const decoder = new TextDecoder();
  let rest = "";
  for await (const chunk of stream) {
    rest += decoder.decode(chunk, { stream: true });
    const parts = rest.split("\n");
    rest = parts.pop() ?? "";
    yield* parts;
  }
}

async function until<T>(what: string, check: () => T | Promise<T>, limit = 60_000, every = 200): Promise<NonNullable<T>> {
  const start = Date.now();
  for (;;) {
    const value = await check();
    if (value) return value as NonNullable<T>;
    if (Date.now() - start > limit) throw new Error(`等待超时：${what}`);
    await Bun.sleep(every);
  }
}

let failures = 0;
function check(what: string, holds: boolean, seen: unknown) {
  if (!holds) failures += 1;
  console.log(`${holds ? "ok  " : "FAIL"} ${what}  ${JSON.stringify(seen)}`);
}

// 源站：内容可复算，支持 Range，按设备限总速度并记下送出的字节。
const content = new Uint8Array(SIZE);
{
  let state = 0x9e3779b9;
  const words = new Uint32Array(content.buffer);
  for (let i = 0; i < words.length; i++) {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    words[i] = state >>> 0;
  }
}
const digest = (bytes: Uint8Array | ArrayBuffer) => new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
let expected = digest(content);
const served = [0, 0];
const rates = [0, ORIGIN_RATE];
const clocks = [0, 0];
for (const index of [0, 1]) {
  // Bun.serve 的流式应答不带 Content-Length，引擎会当作大小未知。
  createServer(async (request, response) => {
    const range = /bytes=(\d+)-(\d*)/.exec(request.headers.range ?? "");
    const from = range ? Number(range[1]) : 0;
    const to = range?.[2] ? Math.min(Number(range[2]), SIZE - 1) : SIZE - 1;
    response.writeHead(range ? 206 : 200, {
      "content-type": "application/octet-stream",
      "content-length": to - from + 1,
      "accept-ranges": "bytes",
      etag: '"fixed-1"',
      ...(range && { "content-range": `bytes ${from}-${to}/${SIZE}` }),
    });
    if (request.method === "HEAD") return void response.end();
    const closed = once(response, "close");
    for (let at = from; at <= to && !response.destroyed; at += 32_768) {
      const chunk = content.subarray(at, Math.min(at + 32_768, to + 1));
      const rate = rates[index] ?? 0;
      if (rate > 0) {
        const start = Math.max(clocks[index] ?? 0, Date.now());
        clocks[index] = start + (chunk.length / rate) * 1000;
        if (start > Date.now()) await Bun.sleep(start - Date.now());
      }
      served[index] = (served[index] ?? 0) + chunk.length;
      if (!response.write(chunk)) {
        await Promise.race([once(response, "drain"), closed]);
      }
    }
    response.end();
  }).listen(ORIGIN_PORT + index, "0.0.0.0");
}

const codes = new Map<string, string>();
async function startServer(): Promise<Subprocess> {
  const log = Bun.file(join(dir, `server-${Date.now()}.log`)).writer();
  const server = Bun.spawn([serverBin], {
    cwd: dir,
    env: {
      PATH: process.env.PATH ?? "",
      RUST_LOG: "info",
      NO_COLOR: "1",
      FLUXCLOUD_ENV: "dev",
      FLUXCLOUD_BIND: `0.0.0.0:${PORT}`,
      FLUXCLOUD_DATABASE_URL: `sqlite://${dir}/cloud.db?mode=rwc`,
      FLUXCLOUD_JWT_SECRET: secrets.jwt,
      FLUXCLOUD_ADMIN_USER: "admin",
      FLUXCLOUD_ADMIN_PASSWORD: secrets.admin,
      FLUXCLOUD_GEOIP_DIR: join(dir, "geoip"),
      FLUXCLOUD_GEOIP_XDB_PATH: join(cloudDir, "data/ip2region.xdb"),
      FLUXCLOUD_FLUXLINK_TICKET_KEY: secrets.ticket,
      FLUXCLOUD_FLUXLINK_TICKET_KEY_ID: "ticket-e2e",
      FLUXCLOUD_FLUXLINK_POLICY_KEY: secrets.policy,
      FLUXCLOUD_FLUXLINK_POLICY_KEY_ID: "policy-e2e",
    },
    stdout: "pipe",
    stderr: "pipe",
  });
  children.push(server);
  for (const stream of [server.stdout, server.stderr]) {
    void (async () => {
      for await (const raw of lines(stream)) {
        const line = raw.replace(/\x1b\[[0-9;]*m/g, "");
        log.write(`${line}\n`);
        log.flush();
        const email = /email=(\S+)/.exec(line)?.[1];
        const code = /code=(\d{6})/.exec(line)?.[1];
        if (email && code) codes.set(email.replaceAll('"', ""), code);
      }
    })();
  }
  await until("服务端启动", async () => {
    if (server.exitCode !== null) throw new Error(`服务端退出了：${server.exitCode}`);
    return (await fetch(`${base}/api/v1/fluxlink/config`).catch(() => null))?.ok;
  });
  return server;
}

async function call<T = any>(method: string, path: string, token: string, body?: unknown): Promise<T> {
  const response = await fetch(`${base}/${path}`, {
    method,
    headers: { "content-type": "application/json", ...(token && { authorization: `Bearer ${token}` }) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  if (!response.ok) throw new Error(`${method} ${path}：${response.status} ${text}`);
  return (text ? JSON.parse(text) : undefined) as T;
}

/** 一台设备：agent 与它拉起的 daemon，各用自己的目录和程序副本。 */
class Host {
  private child?: Subprocess;
  private socket?: WebSocket;
  private readonly calls = new Map<number, { done: (value: any) => void; failed: (error: Error) => void }>();
  private nextId = 1;
  userId = "";
  private readonly home: string;
  private readonly port: number;
  private readonly token = "e2e-access-key-0123456789";

  private constructor(
    readonly name: string,
    private readonly index: number,
    private readonly policy: { keyId: string; key: string },
  ) {
    this.home = join(dir, name);
    this.port = PORT + 10 + index;
  }

  static async start(name: string, index: number, policy: { keyId: string; key: string }): Promise<Host> {
    const host = new Host(name, index, policy);
    await mkdir(join(host.home, "bin"), { recursive: true });
    await copyFile(join(repo, "target/debug/fluxdown-agent"), join(host.home, "bin/fluxdown-agent"));
    await copyFile(join(repo, "target/debug/fluxdownd"), join(host.home, "bin/fluxdownd"));
    await host.launch();
    const email = `${name}@example.com`;
    await host.rpc("agent.auth.sendCode", { email });
    const code = await until("验证码", () => codes.get(email));
    await host.rpc("agent.auth.verifyCode", { email, code });
    const users = new Database(join(dir, "cloud.db"), { readonly: true });
    host.userId = (users.query("select id from users where email = ?").get(email) as { id: string }).id;
    users.close();
    return host;
  }

  private async launch() {
    const log = Bun.file(join(dir, `${this.name}-${Date.now()}.log`));
    this.child = Bun.spawn([join(this.home, "bin/fluxdown-agent"), "--server"], {
      cwd: this.home,
      env: {
        PATH: process.env.PATH ?? "",
        HOME: this.home,
        RUST_LOG: process.env.RUST_LOG ?? "info,fluxdown_agent::community=debug,fluxdown_community=trace,fluxlink_path=info",
        RUST_BACKTRACE: "1",
        NO_COLOR: "1",
        FLUXDOWN_BIND: `127.0.0.1:${this.port}`,
        FLUXDOWN_DAEMON_BIND: `127.0.0.1:${this.port + 10}`,
        FLUXDOWN_TOKEN: this.token,
        FLUXDOWN_DATA_DIR: join(this.home, "data"),
        FLUXDOWN_AGENT_DATA_DIR: join(this.home, "agent"),
        FLUXDOWN_SAVE_DIR: join(this.home, "files"),
        FLUXDOWN_WEBROOT: join(repo, "web/dist"),
        FLUXDOWN_ANALYTICS: "0",
        // 明文地址只允许回环。
        FLUXCLOUD_BASE_URL: `http://127.0.0.1:${PORT}`,
        FLUXDOWN_COMMUNITY_POLICY_KEY: this.policy.key,
        FLUXDOWN_COMMUNITY_POLICY_KEY_ID: this.policy.keyId,
        FLUXDOWN_COMMUNITY_BIND: address ?? "",
        FLUXDOWN_COMMUNITY_ORIGIN: `http://${address}:${ORIGIN_PORT + this.index}`,
        FLUXDOWN_COMMUNITY_PUBLIC_ORIGIN: PUBLIC_ORIGIN,
      },
      stdout: log,
      stderr: log,
    });
    children.push(this.child);
    await until(`${this.name} 的 /rpc`, () => {
      if (this.child?.exitCode !== null) throw new Error(`${this.name} 退出了，见 ${dir}`);
      return this.connect();
    });
    await until(`${this.name} 的 daemon`, () => this.rpc("daemon.config.get").then(() => true, () => false));
  }

  private connect(): Promise<boolean> {
    const token = `fluxdown.token.${Buffer.from(this.token).toString("base64url")}`;
    const socket = new WebSocket(`ws://127.0.0.1:${this.port}/rpc`, ["fluxdown.rpc.v1", token]);
    socket.onmessage = ({ data }) => {
      const frame = JSON.parse(String(data));
      const call = this.calls.get(frame.id);
      if (!call) return;
      this.calls.delete(frame.id);
      if (frame.error) call.failed(new Error(JSON.stringify(frame.error)));
      else call.done(frame.result);
    };
    // 断线后不会再有应答，立即让等待的调用失败。
    socket.onclose = ({ code, reason }) => {
      for (const call of this.calls.values()) call.failed(new Error(`${this.name} 的连接已关闭：${code} ${reason}`));
      this.calls.clear();
    };
    return new Promise((done) => {
      socket.onerror = () => done(false);
      socket.onopen = () => {
        this.socket = socket;
        this.send("system.hello", {
          clientName: "community-e2e",
          clientVersion: "dev",
          minProtocolVersion: MIN_PROTOCOL_VERSION,
          maxProtocolVersion: PROTOCOL_VERSION,
          requestedRole: "agent",
          capabilities: [],
        }).then(() => done(true), () => done(false));
      };
    });
  }

  /** daemon 就绪前连上的，agent 会以 `capabilities-changed` 断开并要求重连。 */
  async rpc<T = any>(method: string, params?: unknown): Promise<T> {
    if (this.socket?.readyState !== WebSocket.OPEN) await until(`${this.name} 重新连接`, () => this.connect());
    try {
      return await this.send<T>(method, params);
    } catch (error) {
      if (!String(error).includes("capabilities-changed")) throw error;
      await until(`${this.name} 重新连接`, () => this.connect());
      return this.send<T>(method, params);
    }
  }

  private send<T = any>(method: string, params?: unknown): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((done, failed) => {
      const expire = setTimeout(() => {
        this.calls.delete(id);
        failed(new Error(`${this.name} 没有应答 ${method}`));
      }, 30_000);
      const settle = <V>(next: (value: V) => void) => (value: V) => {
        clearTimeout(expire);
        next(value);
      };
      this.calls.set(id, { done: settle(done), failed: settle(failed) });
      this.socket?.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }));
    });
  }

  /** 停掉 agent 与 daemon。 */
  async stop() {
    this.socket?.close();
    this.child?.kill("SIGTERM");
    await this.child?.exited;
    const daemon = join(this.home, "bin/fluxdownd");
    const running = () => Bun.spawnSync(["pgrep", "-f", daemon]).success;
    if (running()) Bun.spawnSync(["pkill", "-INT", "-f", daemon]);
    await until(`${this.name} 的 daemon 退出`, () => !running(), 30_000);
  }

  async restart() {
    await this.stop();
    await this.launch();
  }

  async share(enabled: boolean) {
    await this.rpc("agent.community.setLimits", { uploadLimitBytes: UPLOAD_RATE, dailyUploadBytes: 0 });
    const state = await this.rpc("agent.community.setSharing", { enabled });
    if (state.sharing !== enabled) throw new Error(`${this.name} 的共享没有改变：${JSON.stringify(state)}`);
  }

  async download(name: string) {
    const start = Date.now();
    const url = `http://${address}:${ORIGIN_PORT + this.index}/pub/sample.iso`;
    const saveDir = join(this.home, "files");
    const request = { url, fileName: name, saveDir };
    const { taskId } = await this.rpc("daemon.task.create", { request, unattended: true, freshDownload: true });
    const task = await until(`${this.name} 下载 ${name}`, async () => {
      const task = await this.rpc("daemon.task.get", { id: taskId });
      return task.status === 3 || task.status === 4 ? task : null;
    }, 300_000);
    const path = join(task.saveDir, task.fileName);
    const good = task.status === 3 && digest(await Bun.file(path).arrayBuffer()) === expected;
    return { status: task.status, path, elapsedMs: Date.now() - start, good, peerBytes: task.sourceBytes?.peerBytes ?? 0 };
  }

  month = async () => (await this.rpc("agent.community.refresh")).account.month;
}

try {
  const build = ["cargo", "build", "-p", "fluxdown_agent", "-p", "fluxdown_daemon"];
  const built = Bun.spawnSync(build, { cwd: repo, stdout: "inherit", stderr: "pipe" });
  if (!built.success) throw new Error(built.stderr.toString());
  let server = await startServer();
  const token = (await call("POST", "admin/api/auth/login", "", { username: "admin", password: secrets.admin })).token;
  const admin = <T = any>(method: string, path: string, body?: unknown) => call<T>(method, `admin/api/${path}`, token, body);
  const apps = await admin("GET", "fluxlink/apps");
  if (!JSON.stringify(apps).includes('"appId":1,')) {
    await admin("POST", "fluxlink/apps", { appId: 1, name: "FluxDown", reason: "联调" });
  }
  const current = await admin("GET", "fluxlink/settings");
  await admin("PUT", "fluxlink/settings", {
    settings: { ...current, enabled: true, connectionReports: true, ticketLifetimeSecs: TICKET_SECS },
    base: current,
    reason: "联调",
  });
  const config = await call("GET", "api/v1/fluxlink/config?appId=1", "");
  console.log("policyKey", config.policyKey);
  const policy = { keyId: config.policyKey.keyId, key: config.policyKey.publicKey ?? config.policyKey.key };

  const giver = await Host.start("giver", 0, policy);
  /** 第一台设备正在公告。 */
  const online = async () => {
    const { items } = await admin("GET", "fluxlink/peers?online=true");
    return items.some((peer: { userId: string }) => peer.userId === giver.userId);
  };
  const taker = await Host.start("taker", 1, policy);

  await giver.share(true);
  const first = await giver.download("sample.iso");
  check("第一台设备从源站下载完成", first.good, first);

  const pending = await until("内容提交审核", async () => (await admin("GET", "fluxlink/contents")).items?.[0]);
  const detail = await admin("GET", `fluxlink/contents/${pending.id}`);
  if (detail.content.status !== "active") {
    await admin("POST", `fluxlink/contents/${pending.id}/review`, {
      updatedAt: detail.content.updatedAt,
      status: "active",
      classes: ["data"],
      evidence: "本地生成",
      reason: "联调",
    });
    await admin("POST", `fluxlink/mappings/${detail.mappings[0].id}/decision`, { action: "approve", reason: "联调" });
  }
  // 放行之后宿主隔几小时才会再查；启动时总会查一次。
  await giver.restart();
  await until("已放行的文件得到公告", online, 60_000, 1000);
  await Bun.sleep(2000);

  served[1] = 0;
  const second = await taker.download("second.iso");
  const fromPeers = SIZE - served[1];
  check("第二台设备的文件完整", second.good, second);
  check("一部分来自第一台设备", fromPeers > SIZE * 0.2, { origin: served[1], fromPeers });
  // 源站可能多发被拆分丢弃的部分，因此任务记下的不会更少。
  check("任务记下来自社区的字节", second.peerBytes >= fromPeers && second.peerBytes < SIZE, {
    peerBytes: second.peerBytes,
    fromPeers,
  });
  if (fromPeers <= 0) throw new Error("没有用到第一台设备，后面的检查没有意义");
  check("上传没有超过用户的上限", fromPeers / (second.elapsedMs / 1000) < UPLOAD_RATE * 1.1, {
    rate: Math.round(fromPeers / (second.elapsedMs / 1000)),
  });

  const [given, taken] = await until("双方的月度统计", async () => {
    const [a, b] = [await giver.month(), await taker.month()];
    return a.uploadedBytes > 0 && b.downloadedBytes > 0 ? [a, b] : null;
  }, 400_000, 5000);
  check("帮助方的本月贡献", given.uploadedBytes > SIZE * 0.2 && given.timesHelped >= 1, given);
  check("受助方的本月加速", taken.downloadedBytes === given.uploadedBytes, taken);

  const finished = await until("云端记下下载结果", () => {
    const db = new Database(join(dir, "cloud.db"), { readonly: true });
    const row = db.query("select verification, peer_bytes as peerBytes, origin_bytes as originBytes from fluxlink_downloads where user_id = ? and verification <> ''").get(taker.userId);
    db.close();
    return row as { verification: string; peerBytes: number; originBytes: number } | null;
  }, 60_000, 1000);

  await giver.share(false);
  await until("公告撤回", async () => !(await online()), 60_000, 1000);
  rates[1] = 0;
  served[1] = 0;
  const third = await taker.download("third.iso");
  check("关闭共享之后全部来自源站", third.good && served[1] >= SIZE, { ...third, origin: served[1] });

  await giver.share(true);
  const again = await giver.download("again.iso");
  check("重新打开共享后再次下载", again.good, again);
  await until("再次公告", online, 60_000, 1000);
  rates[1] = ORIGIN_RATE;
  served[1] = 0;
  const running = taker.download("fourth.iso");
  await Bun.sleep(10_000);
  server.kill();
  await server.exited;
  const fourth = await running;
  check("控制面中途掉线，下载照常完成", fourth.good && served[1] < SIZE, { ...fourth, origin: served[1] });

  server = await startServer();
  await until("服务端恢复后再次公告", online, 120_000, 1000);

  // 源站换了内容，ETag 却没有变：对端仍持有旧文件。
  for (let at = 0; at < SIZE; at += 65_536) content[at] = (content[at] ?? 0) ^ 1;
  expected = digest(content);
  served[1] = 0;
  const fifth = await taker.download("fifth.iso");
  check("与源站不一致时改从源站下完", fifth.good && fifth.peerBytes === 0 && served[1] > SIZE, {
    ...fifth,
    origin: served[1],
  });
  const mismatch = await until("云端记下不一致", () => {
    const db = new Database(join(dir, "cloud.db"), { readonly: true });
    const row = db.query("select mismatch_mapping as mapping from fluxlink_downloads where user_id = ? and mismatch_mapping is not null").get(taker.userId);
    db.close();
    return row as { mapping: string } | null;
  }, 60_000, 1000);

  const left = Date.now();
  await giver.rpc("agent.auth.logout");
  const farewellMs = Date.now() - left;
  check("退出登录时撤回公告", !(await online()) && farewellMs < 9000, { farewellMs });
  const signedOut = await giver.rpc("agent.community.get");
  check("退出后不再共享", !signedOut.signedIn && !signedOut.sharing, signedOut);

  const { files } = await taker.rpc("agent.community.files");
  check("列出来自社区的文件", files.length === 1 && files[0].fileName === "sample.iso", files);
  check("云端记下不一致的是哪条记录", mismatch.mapping === files[0]?.mappingId, mismatch);
  const report = { mappingId: files[0]?.mappingId, category: "other", detail: "e2e" };
  await taker.rpc("agent.community.report", report);
  const again2 = await taker.rpc("agent.community.report", report).then(() => "", String);
  check("举报已提交，重复的被拒绝", /conflict/i.test(again2), again2);

  const account = join(dir, "taker", "data", "community", taker.userId);
  const existed = existsSync(account);
  codes.delete("taker@example.com");
  await taker.rpc("agent.profile.sendDeleteCode");
  const code = await until("注销验证码", () => codes.get("taker@example.com"));
  await taker.rpc("agent.profile.deleteAccount", { code });
  await until("注销后删除本机记录", () => !existsSync(account), 30_000, 200);
  check("注销账号后删除本机记录", existed, { existed });
  for (const host of [giver, taker]) await host.stop();
  const db = new Database(join(dir, "cloud.db"), { readonly: true });
  check("云端记下下载结果", finished?.verification === "community" && finished.peerBytes > 0, finished);
  const joined = db.query("select label, sum(reports) as n from fluxlink_connection_stats where dimension = 'path' group by label").all();
  check("云端记下连接结果", joined.length > 0, joined);
  console.log("tickets", db.query("select count(*) as tickets from fluxlink_tickets").get());
  console.log("receipts", db.query("select terminal_code, count(*) as n, sum(verified_bytes) as got, sum(sent_bytes) as sent from fluxlink_receipts group by terminal_code").all());
  db.close();
} catch (error) {
  failures += 1;
  console.error(error);
} finally {
  for (const child of children) child.kill();
}
if (failures > 0 || process.env.KEEP) console.log(`日志保留在 ${dir}`);
else if (existsSync(dir)) await rm(dir, { recursive: true, force: true });
process.exit(failures > 0 ? 1 : 0);
