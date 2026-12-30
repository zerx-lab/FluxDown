import { type App, describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import {
  type BtFilesDto,
  type BtPeerDto,
  type BtStatusDto,
  type Ed2kStatusDto,
  METHOD,
  type SetSeedLimitsParams,
  TASK_STATUS,
  type TaskSetPiecePickingParams,
} from "../../../shared/protocol";
import type { StartOptions } from "../../group/__tests__/harness";
import { stableOrder } from "../task/order";
import { downloading, openSection, patchTask } from "./harness";

const OK = { ok: true };
/** 速度按比特显示。 */
const IN_BITS: StartOptions = { params: { prefs: { "mobile.speed_unit": "bits" } } };

/** 开关此刻显示为打开。 */
const isOn = (app: App, selector: string): boolean => app.accessibility(selector)?.checked === "true";

const peer = (addr: string, patch: Partial<BtPeerDto> = {}): BtPeerDto => ({
  addr,
  client: "qBittorrent 5.1",
  transport: "tcp",
  downloaded: 0,
  uploaded: 1024,
  downBps: 0,
  upBps: 1024,
  ...patch,
});

const swarm = (peers: BtPeerDto[]): BtStatusDto => ({
  dhtEnabled: true,
  peerCounts: { live: peers.length, connecting: 0, queued: 0, seen: peers.length, dead: 0 },
  trackers: [],
  peers,
});

describe("文件", () => {
  const files = (): BtFilesDto => ({
    editable: true,
    files: [
      { index: 0, path: "disc/a.iso", size: 2048, downloaded: 0, priority: 1 },
      { index: 1, path: "disc/b.txt", size: 1024, downloaded: 0, priority: 1 },
    ],
  });

  test("磁力任务还没有元数据时说明在等什么，停着的可以开始", async () => {
    const { app, core, fake, until } = await openSection("文件", (core) =>
      patchTask(core, { ...downloading, totalBytes: 0, fileName: "" }),
    );
    await until("正在获取种子信息");
    patchTask(core, { ...downloading, status: TASK_STATUS.paused, totalBytes: 0, fileName: "" });
    await until("还没有种子信息");
    await app.press("role:button[开始任务]");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_RESUME).length === 1);
    expect(fake.argsOf(METHOD.DAEMON_TASK_BT_FILES)).toEqual([]);
  });

  test("取消勾选即不下载，最后一个不能取消", async () => {
    const { app, fake, until } = await openSection("文件", (core) => {
      patchTask(core, downloading);
      core.respond(METHOD.DAEMON_TASK_BT_FILES, files);
      core.respond(METHOD.DAEMON_TASK_SET_FILE_PRIORITIES, () => OK);
    });
    await until("a.iso");
    await app.press("label:下载 disc");
    await until("至少保留一个要下载的文件");
    expect(fake.argsOf(METHOD.DAEMON_TASK_SET_FILE_PRIORITIES)).toEqual([]);
    await app.press("label:下载 b.txt");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_SET_FILE_PRIORITIES).length === 1);
    expect(fake.argsOf(METHOD.DAEMON_TASK_SET_FILE_PRIORITIES)[0]).toEqual({
      taskId: "t-seed",
      priorities: [{ index: 1, priority: 0 }],
    });
  });
});

describe("下载方式", () => {
  const PICK = METHOD.DAEMON_TASK_SET_PIECE_PICKING;
  const SEQUENTIAL = "role:switch[按顺序下载]";

  /** `onSet`：主机答复之前做的事。 */
  const openPicking = async (onSet: (core: FakeCore, sequential: boolean) => void = () => {}) => {
    const screen = await openSection(
      "文件",
      (core) => {
        patchTask(core, downloading);
        core.respond(METHOD.DAEMON_TASK_BT_FILES, () => ({
          editable: true,
          files: [{ index: 0, path: "a.iso", size: 2048, downloaded: 0, priority: 1 }],
        }));
        core.respond(PICK, (params) => {
          onSet(core, (params as TaskSetPiecePickingParams).sequential === true);
          return OK;
        });
      },
      { clock: {} },
    );
    await screen.app.waitFor(SEQUENTIAL);
    return screen;
  };

  test("主机接受后、新值推到之前不闪回，之后以主机为准", async () => {
    const { app, core, fake } = await openPicking();
    await app.press(SEQUENTIAL);
    await app.waitUntil(() => fake.argsOf(PICK).length === 1);
    expect(fake.argsOf(PICK)).toEqual([{ taskId: "t-seed", sequential: true }]);
    // 先到的是别的变化，其中的开关还是旧值。
    patchTask(core, { downloadedBytes: 1536 });
    await app.wait(1000);
    expect(isOn(app, SEQUENTIAL)).toBe(true);
    patchTask(core, { btSequential: true });
    await app.wait(3000);
    expect(isOn(app, SEQUENTIAL)).toBe(true);
    patchTask(core, { btSequential: false });
    await app.waitUntil(() => !isOn(app, SEQUENTIAL));
  });

  test("连拨两次以最后一次为准，先回来的结果与推送不改它", async () => {
    const { app, core, fake } = await openPicking((core, btSequential) => patchTask(core, { btSequential }));
    const releaseFirst = fake.hold(PICK);
    await app.press(SEQUENTIAL);
    await app.waitUntil(() => fake.argsOf(PICK).length === 1);
    await app.press(SEQUENTIAL);
    expect(isOn(app, SEQUENTIAL)).toBe(false);
    releaseFirst();
    const releaseLast = fake.hold(PICK);
    await app.waitUntil(() => fake.argsOf(PICK).length === 2);
    await app.wait(100);
    expect(core.task("t-seed").btSequential).toBe(true);
    expect(isOn(app, SEQUENTIAL)).toBe(false);
    releaseLast();
    await app.waitUntil(() => !core.task("t-seed").btSequential);
    await app.wait(3000);
    expect(isOn(app, SEQUENTIAL)).toBe(false);
    expect(fake.argsOf(PICK)).toEqual([
      { taskId: "t-seed", sequential: true },
      { taskId: "t-seed", sequential: false },
    ]);
  });
});

describe("大种子", () => {
  const TOTAL = 20_000;

  test("两万个文件每轮都有进度时，列表与批量调整仍可操作", async () => {
    let step = 0;
    const { app, fake, until, says } = await openSection("文件", (core) => {
      patchTask(core, downloading);
      core.respond(METHOD.DAEMON_TASK_BT_FILES, () => {
        step += 1;
        return {
          editable: true,
          files: Array.from({ length: TOTAL }, (_, index) => ({
            index,
            path: `合集/${index % 20}/第 ${index} 集.mkv`,
            size: 1000,
            downloaded: (step * 7 + index) % 1000,
            priority: 1,
          })),
        };
      });
      core.respond(METHOD.DAEMON_TASK_SET_FILE_PRIORITIES, () => OK);
    });
    await until("批量调整");
    await app.press("role:button[批量调整]");
    await app.waitUntil(() => app.shows("role:button[选择匹配项]"));
    await app.press("role:button[选择匹配项]");
    await until(`已选 ${TOTAL} 个`);
    const seen = step;
    await app.waitUntil(() => step >= seen + 2, { timeout: 8000 });
    await app.press("id:bt-pick-f:0");
    await until(`已选 ${TOTAL - 1} 个`);
    await app.press("role:button[设置优先级]");
    await app.waitUntil(() => app.shows("text:高"));
    await app.press("text:高");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_SET_FILE_PRIORITIES).length === 1);
    expect(says("这个页面出错了")).toBe(false);
  });
});

describe("批量调整", () => {
  test("选中匹配的文件，一次设好优先级", async () => {
    const { app, fake, until } = await openSection("文件", (core) => {
      patchTask(core, downloading);
      core.respond(METHOD.DAEMON_TASK_BT_FILES, () => ({
        editable: true,
        files: [1, 2, 3].map((index) => ({ index, path: `disc/${index}.mkv`, size: 1024, downloaded: 0, priority: 1 })),
      }));
      core.respond(METHOD.DAEMON_TASK_SET_FILE_PRIORITIES, () => OK);
    });
    await until("批量调整");
    await app.press("role:button[批量调整]");
    await app.waitUntil(() => app.shows("role:button[选择匹配项]"));
    await app.press("role:button[选择匹配项]");
    await until("已选 3 个");
    await app.press("role:button[设置优先级]");
    await app.waitUntil(() => app.shows("text:高"));
    await app.press("text:高");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_SET_FILE_PRIORITIES).length === 1);
    const [sent] = fake.argsOf<{ priorities: { index: number }[] }>(METHOD.DAEMON_TASK_SET_FILE_PRIORITIES);
    expect(sent?.priorities.map((item) => item.index)).toEqual([1, 2, 3]);
  });
});

describe("断线", () => {
  test("正在重命名时断线，回车不发请求也不改名", async () => {
    const { app, core, fake, until, says } = await openSection("文件", (core) => {
      patchTask(core, downloading);
      core.respond(METHOD.DAEMON_TASK_BT_FILES, () => ({
        editable: true,
        files: [{ index: 0, path: "disc/a.iso", size: 2048, downloaded: 0, priority: 1 }],
      }));
      core.respond(METHOD.DAEMON_TASK_RENAME_BT_FILE, () => OK);
    });
    await until("a.iso");
    await app.press("text:a.iso");
    await app.waitUntil(() => app.shows("text:重命名…"));
    await app.press("text:重命名…");
    await app.waitFor("id:bt-rename-input");
    await app.type("id:bt-rename-input", "x");
    core.disconnect();
    await app.waitUntil(() => !app.enabled("id:bt-rename-save"));
    await app.submit("id:bt-rename-input");
    expect(fake.argsOf(METHOD.DAEMON_TASK_RENAME_BT_FILE)).toEqual([]);
    expect(says("a.isox")).toBe(false);
  });
});

describe("Tracker", () => {
  test("失败原因写在行内；刷新失败时保留上一次的结果", async () => {
    let broken = false;
    const { app, fake, until, says } = await openSection("Tracker", (core) => {
      core.respond(METHOD.DAEMON_TASK_REANNOUNCE, () => OK);
      core.respond(METHOD.DAEMON_TASK_BT_STATUS, () => {
        if (broken) throw new Error("busy");
        return {
          ...swarm([]),
          trackers: [
            { url: "udp://one.example:80/announce", source: "torrent", status: "working", peers: 5 },
            { url: "udp://two.example:80/announce", source: "session", status: "notWorking", message: "Timed out" },
          ],
        } satisfies BtStatusDto;
      });
    });
    await until("Timed out");
    broken = true;
    await app.press("role:button[强制汇报]");
    await until("没能刷新");
    expect(fake.argsOf(METHOD.DAEMON_TASK_REANNOUNCE)).toEqual([{ taskId: "t-seed" }]);
    expect(says("udp://one.example:80/announce")).toBe(true);
  });
});

describe("eD2K 来源", () => {
  test("列出来源并能改同时连接数", async () => {
    const status: Ed2kStatusDto = {
      phase: "downloading",
      fileHash: "31d6cfe0d16ae931b73c59d7e0c089c0",
      partsTotal: 4,
      partsDone: 1,
      maxSources: 8,
      network: { id: "low", upnp: "disabled", upnpEnabled: false, kadEnabled: false, kadNodes: 0, serverCount: 0 },
      peerCounts: { total: 1, transferring: 1, connected: 0, queued: 0, connecting: 0, cooldown: 0, failed: 0, banned: 0 },
      peers: [{ addr: "10.0.0.9:4662", origin: "server", state: "transferring", downBps: 2048 }],
      servers: [],
      kad: { phase: "idle", bootstrapNodes: 0, responded: 0, discovered: 0, sources: 0, nodes: [] },
    };
    const { app, fake, until } = await openSection("来源", (core) => {
      patchTask(core, {
        ...downloading,
        url: "ed2k://|file|a.iso|4096|31d6cfe0d16ae931b73c59d7e0c089c0|/",
        fileName: "a.iso",
      });
      core.respond(METHOD.DAEMON_TASK_ED2K_STATUS, () => status);
      core.respond(METHOD.DAEMON_TASK_SET_SEGMENTS, () => OK);
    });
    await until("10.0.0.9:4662");
    await app.press("text:同时连接来源数");
    await app.waitUntil(() => app.shows("text:3"));
    await app.press("text:3");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_SET_SEGMENTS).length === 1);
    expect(fake.argsOf(METHOD.DAEMON_TASK_SET_SEGMENTS)[0]).toEqual({ taskId: "t-seed", segments: 3 });
  });
});

describe("连接", () => {
  test("主机重排后各行位置不变，封禁作用于整个 IP 组", async () => {
    const guarded = { ipGroup: "10.0.0.2", suspicion: "strong", rules: ["excessive"], action: "throttle" } as const;
    let peers = [peer("10.0.0.1:1"), peer("10.0.0.2:2", { ...guarded, rules: [...guarded.rules] }), peer("10.0.0.3:3")];
    const { app, fake, until } = await openSection("连接", (core) => {
      core.respond(METHOD.DAEMON_TASK_BT_STATUS, () => swarm(peers));
      core.respond(METHOD.DAEMON_BT_GUARD_ENTRIES_ADD, () => OK);
    });
    await until("10.0.0.1:1");
    const shown = () => app.texts().filter((text) => /^10\.0\.0\.\d:\d$/.test(text));
    const before = shown();
    peers = [peer("10.0.0.3:3"), peer("10.0.0.4:4"), ...peers.slice(1, 2), peer("10.0.0.1:1")];
    await app.waitUntil(() => shown().length === 4, { timeout: 6000 });
    expect(shown()).toEqual([...before, "10.0.0.4:4"]);

    await app.press("text:10.0.0.2:2");
    await app.waitUntil(() => app.shows("text:临时封禁 1 天"));
    await app.press("text:临时封禁 1 天");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_BT_GUARD_ENTRIES_ADD).length === 1);
    expect(fake.argsOf(METHOD.DAEMON_BT_GUARD_ENTRIES_ADD)[0]).toEqual({
      cidr: "10.0.0.2",
      action: "ban",
      durationSecs: 86_400,
      reason: "",
    });
  });

  test("确认封禁客户端期间换了主机：不写进新主机，失败时写明原来那台", async () => {
    let closed: Promise<void> | undefined;
    const { app, fake, until } = await openSection(
      "连接",
      (core, { handlers }) => {
        core.respond(METHOD.DAEMON_TASK_BT_STATUS, () => swarm([peer("10.0.0.2:2", { ipGroup: "10.0.0.2" })]));
        const close = handlers["session.close"]!;
        closed = new Promise((resolve) => {
          handlers["session.close"] = (args) => close(args).finally(resolve);
        });
      },
      { pushWhileAsking: true },
    );
    const switchAndAgree = async (): Promise<string> => {
      fake.emit("open", { target: "downloads", hostId: "nas" });
      await closed;
      return "封禁客户端";
    };
    let answer: Promise<string> | undefined;
    app.onDialog(() => (answer ??= switchAndAgree()));
    await until("10.0.0.2:2");
    await app.press("text:10.0.0.2:2");
    await app.waitFor("text:封禁此客户端…");
    await app.press("text:封禁此客户端…");
    await until("没有连上「本机」，这次操作没有发出");
    expect(JSON.stringify(fake.core("nas").snapshot.daemon.config)).not.toContain("qBittorrent");
  });

  test("离开者的位置由新来的填上，其余不动", () => {
    expect(stableOrder(["a", "b", "c"], ["c", "d", "a"])).toEqual(["a", "d", "c"]);
    expect(stableOrder(["a", "b", "c"], ["c", "a"])).toEqual(["a", "c"]);
    const same = ["a", "b"];
    expect(stableOrder(same, ["b", "a"])).toBe(same);
  });
});

describe("做种", () => {
  test("速度按 Mbps 显示时，限速仍按字节写，与输入框一致", async () => {
    const { until } = await openSection("做种", (core) => patchTask(core, { seedUploadLimitBps: 2 * 1024 * 1024 }), IN_BITS);
    await until("2.0\u00a0MB/s");
  });

  test("停止做种，行内补充句写出分享率", async () => {
    const { app, fake, until } = await openSection("做种");
    await until("分享率 0.51");
    await app.press("role:button[停止做种]");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_PAUSE).length === 1);
    expect(fake.argsOf(METHOD.DAEMON_TASK_PAUSE)[0]).toEqual({ taskId: "t-seed" });
  });

  test("旧主机保存后不推送：连改两项都留得住，别处的修改仍会显示", async () => {
    const { app, core, fake, until } = await openSection("做种", (core) => {
      patchTask(core, { seedRatioLimitMilli: -2, seedTimeLimitMinutes: -2 });
      core.respond(METHOD.DAEMON_TASK_SET_SEED_LIMITS, () => OK);
    });
    const change = async (id: string, text: string) => {
      const sent = fake.argsOf(METHOD.DAEMON_TASK_SET_SEED_LIMITS).length;
      await app.press(`id:${id}`);
      await app.waitUntil(() => app.shows("text:自定义"));
      await app.press("text:自定义");
      await app.clear("id:seed-limit-value");
      await app.type("id:seed-limit-value", text);
      await app.press("role:button[保存]");
      await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_SET_SEED_LIMITS).length === sent + 1);
      await app.waitUntil(() => !app.shows("id:seed-limit-value"));
    };
    await change("seed-ratioLimitMilli", "2.5");
    await until("2.50");
    await change("seed-seedTimeLimitMinutes", "60");
    expect(fake.argsOf<SetSeedLimitsParams>(METHOD.DAEMON_TASK_SET_SEED_LIMITS)[1]).toMatchObject({
      ratioLimitMilli: 2500,
      seedTimeLimitMinutes: 60,
    });
    patchTask(core, { seedRatioLimitMilli: 3000 });
    await until("3.00");
  });

  test("超级做种没有写成时恢复原值，并提示原因", async () => {
    const SET = METHOD.DAEMON_TASK_SET_SUPER_SEEDING;
    const SUPER = "role:switch[超级做种]";
    const { app, fake, until } = await openSection("做种");
    fake.fail(SET, new BridgeError("notFound", "not-found"));
    const release = fake.hold(SET);
    await app.waitFor(SUPER);
    await app.press(SUPER);
    expect(isOn(app, SUPER)).toBe(true);
    release();
    await until("要找的内容已经不在了");
    expect(isOn(app, SUPER)).toBe(false);
    expect(fake.argsOf(SET)).toEqual([{ taskId: "t-seed", enabled: true }]);
  });

  test("状态码能说明时不带英文原文，没能开始做种时给出原因", async () => {
    const { core, until, says } = await openSection("做种", (core) =>
      patchTask(core, { seedingStatus: 4, seedingMessage: "stopped by user" }),
    );
    await until("已手动停止");
    expect(says("stopped by user")).toBe(false);
    patchTask(core, { seedingStatus: 4, seedingMessage: "could not start seeding: port in use" });
    await until("没能开始做种");
    expect(says("已手动停止")).toBe(false);
  });

  test("改一项停止条件时，其余几项原样带上", async () => {
    const { app, fake } = await openSection("做种", (core) => {
      patchTask(core, { seedTimeLimitMinutes: 90, seedRatioLimitMilli: -2, seedUploadLimitBps: 4096 });
      core.respond(METHOD.DAEMON_TASK_SET_SEED_LIMITS, () => OK);
    });
    await app.press("id:seed-ratioLimitMilli");
    await app.waitUntil(() => app.shows("text:自定义"));
    await app.press("text:自定义");
    await app.clear("id:seed-limit-value");
    await app.type("id:seed-limit-value", "0");
    expect(app.enabled("role:button[保存]")).toBe(false);
    await app.clear("id:seed-limit-value");
    await app.type("id:seed-limit-value", "2,5");
    await app.press("role:button[保存]");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_SET_SEED_LIMITS).length === 1);
    expect(fake.argsOf<SetSeedLimitsParams>(METHOD.DAEMON_TASK_SET_SEED_LIMITS)[0]).toMatchObject({
      taskId: "t-seed",
      ratioLimitMilli: 2500,
      seedTimeLimitMinutes: 90,
      uploadLimitBps: 4096,
    });
  });
});
