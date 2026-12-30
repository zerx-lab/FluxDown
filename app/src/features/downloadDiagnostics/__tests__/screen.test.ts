import { describe, expect, test } from "nsh/test";
import { createFakeHost } from "../../../bridge/fake/host";
import { CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS, type DownloadDiagnosticReport } from "../../../shared/protocol";
import { openFixture } from "../../../shell/__tests__/harness";

const SNAPSHOT = "agent.downloadDiagnostics.snapshot";
const PLAN = "agent.downloadDiagnostics.plan";
const RUN = "agent.downloadDiagnostics.run";
const CANCEL = "agent.downloadDiagnostics.cancel";
const TARGET = "/mnt/nas/Downloads/private";
const REPORT: DownloadDiagnosticReport = {
  reportId: "report-1",
  findings: [{ code: "hostConnected", layer: "device", level: "ok" }],
  checks: ["directory"],
  summary: "SECRET=do-not-copy",
};

async function setup(mode: "task" | "environment" = "environment", supported = true, store = false) {
  const fake = createFakeHost({ currentId: "nas", ...(store ? { params: { flavor: "store", platform: "ios" } } : {}) });
  const core = fake.core("nas");
  if (supported) core.hello.capabilities.push(CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS);
  core.respond(SNAPSHOT, (params) => ({
    ...REPORT, ...(params as object), ...(store ? { findings: [
      { code: "hostConnected", level: "ok", layer: "device" },
      { code: "btLimit", level: "info", layer: "policy", value: 100 },
    ] } : {}),
  }));
  core.respond(PLAN, () => ({ ticket: "ticket-1", target: TARGET, checks: ["directory"] }));
  core.respond(RUN, () => ({ ...REPORT, ...(mode === "task" ? { taskId: "t-iso" } : {}), findings: [{ code: "directoryOk", layer: "device", level: "ok" }] }));
  core.respond(CANCEL, () => null);
  const shell = await openFixture(fake, "./fixtures/screen.tsx", { height: 1800 });
  if (mode === "task") {
    await shell.app.press("打开下载任务");
    await shell.app.waitFor("id:task-more");
    await shell.app.press("id:task-more");
    await shell.app.press("role:menuitem[诊断]");
  } else {
    await shell.app.press("打开维护");
    await shell.app.waitFor("id:maintenance-download-diagnostics");
    await shell.app.press("id:maintenance-download-diagnostics");
  }
  return { ...shell, core };
}

describe("NSH 下载主机诊断", () => {
  test("环境快速检查不写磁盘；明确确认后才执行原票据，摘要脱敏", async () => {
    const { app, fake, says } = await setup();
    expect(fake.argsOf(SNAPSHOT)).toEqual([]);
    await app.press("id:download-diag-quick");
    await app.waitFor("id:download-diag-plan");
    expect(fake.argsOf(SNAPSHOT)).toEqual([{}]);
    expect(fake.argsOf(PLAN)).toEqual([]);
    await app.press("id:download-diag-preview");
    await app.waitFor("id:download-diag-copy");
    expect(says("SECRET")).toBe(false);
    await app.press("id:download-diag-copy");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    expect(fake.argsOf("clipboard.write")).toEqual([{ text: "hostConnected" }]);
    await app.press("id:download-diag-plan");
    await app.waitFor("id:download-diag-confirm");
    expect(fake.argsOf(PLAN)).toEqual([{ reportId: REPORT.reportId, checks: ["directory"] }]);
    expect(fake.argsOf(RUN)).toEqual([]);
    expect(says(TARGET)).toBe(true);
    expect(says("书房 NAS")).toBe(true);
    await app.press("id:download-diag-confirm");
    await app.waitFor("id:download-diag-plan");
    expect(fake.argsOf(RUN)).toEqual([{ ticket: "ticket-1" }]);
    expect(fake.argsOf(CANCEL)).toEqual([]);
  });

  test("从任务菜单打开、报告绑定任务；取消只撤销，未执行", async () => {
    const { app, fake } = await setup("task");
    await app.press("id:download-diag-quick");
    await app.waitFor("id:download-diag-plan");
    expect(fake.argsOf(SNAPSHOT)).toEqual([{ taskId: "t-iso" }]);
    await app.press("id:download-diag-plan");
    await app.waitFor("id:download-diag-cancel");
    await app.press("id:download-diag-cancel");
    await app.waitUntil(() => fake.argsOf(CANCEL).length === 1);
    expect(fake.argsOf(CANCEL)).toEqual([{ ticket: "ticket-1" }]);
    expect(fake.argsOf(RUN)).toEqual([]);
  });

  test("新限速策略代次使确认失效", async () => {
    const { app, fake, core } = await setup("task");
    await app.press("id:download-diag-quick");
    await app.waitFor("id:download-diag-plan");
    await app.press("id:download-diag-plan");
    await app.waitFor("id:download-diag-confirm");
    core.daemon({ type: "runtimeStatsChanged", data: { ...core.snapshot.daemon.runtimeStats, downloadPolicyEpoch: 1 } });
    await app.waitUntil(() => fake.argsOf(CANCEL).length === 1);
    await app.waitFor("id:download-diag-confirm", { state: "gone" });
    expect(fake.argsOf(RUN)).toEqual([]);
  });

  test("计划在旧授权作废后才到达也撤销，不显示旧路径", async () => {
    const { app, fake, core } = await setup();
    await app.press("id:download-diag-quick");
    await app.waitFor("id:download-diag-plan");
    const answer = fake.hold(PLAN);
    await app.press("id:download-diag-plan");
    await app.waitUntil(() => fake.argsOf(PLAN).length === 1);
    core.daemon({ type: "runtimeStatsChanged", data: { ...core.snapshot.daemon.runtimeStats, downloadPolicyEpoch: 2 } });
    answer();
    await app.waitUntil(() => fake.argsOf(CANCEL).length === 1);
    expect(app.shows("id:download-diag-confirm")).toBe(false);
    expect(fake.argsOf(RUN)).toEqual([]);
  });

  test("商店版不显示或复制完整版的诊断事实", async () => {
    const { app, fake, says } = await setup("task", true, true);
    await app.press("id:download-diag-quick");
    await app.waitFor("id:download-diag-preview");
    await app.press("id:download-diag-preview");
    await app.waitFor("id:download-diag-copy");
    expect(says("BitTorrent")).toBe(false);
    expect(says("btLimit")).toBe(false);
    await app.press("id:download-diag-copy");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    expect(fake.argsOf("clipboard.write")).toEqual([{ text: "hostConnected" }]);
  });

  test("不支持的旧主机不触发 RPC", async () => {
    const { fake, until } = await setup("environment", false);
    await until("此服务器不支持下载诊断");
    expect(fake.argsOf(SNAPSHOT)).toEqual([]);
    expect(fake.argsOf(PLAN)).toEqual([]);
  });
});
