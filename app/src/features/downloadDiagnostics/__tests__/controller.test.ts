import { describe, expect, test } from "nsh/test";
import { sampleHello, sampleSnapshot } from "../../../bridge/fake/samples";
import type { RpcState } from "../../../shared/diagnostics";
import type { DownloadDiagnosticPlan, DownloadDiagnosticReport } from "../../../shared/protocol";
import { DiagnosticController, type DiagnosticState } from "../controller";

const REPORT: DownloadDiagnosticReport = {
  reportId: "r",
  findings: [{ code: "hostConnected", level: "ok", layer: "device" }],
  checks: ["directory"], summary: "",
};
const PLAN: DownloadDiagnosticPlan = { ticket: "ticket", target: "/mnt/nas", checks: ["directory"] };

function gate<T>() {
  let release!: (value: T) => void;
  const promise = new Promise<T>((resolve) => { release = resolve; });
  return { promise, release };
}

function setup(params: {
  plan?: () => DownloadDiagnosticPlan | Promise<DownloadDiagnosticPlan>;
  run?: () => DownloadDiagnosticReport | Promise<DownloadDiagnosticReport>;
  cancel?: () => null | Promise<null>;
} = {}) {
  const hello = sampleHello("owner");
  const view: RpcState = {
    snapshot: sampleSnapshot({ now: 0, saveDir: "/mnt/nas", flavor: "full" }),
    hello, connection: { phase: "ready", attempt: 0, nextRetryAt: null, lastError: null, restarting: false }, tableLoad: null,
  };
  let owner = { id: "session-1", hello };
  let active = true;
  let now = 0;
  let state: DiagnosticState = { phase: "idle" };
  const runs: string[] = [];
  const cancels: string[] = [];
  const controller = new DiagnosticController(undefined, {
    snapshot: async () => REPORT,
    plan: async () => params.plan?.() ?? PLAN,
    run: async ({ ticket }) => { runs.push(ticket); return params.run?.() ?? REPORT; },
    cancel: async ({ ticket }) => { cancels.push(ticket); return params.cancel?.() ?? null; },
  }, () => active ? { owner, view } : null, () => owner, (value) => { state = value; }, () => now);
  return {
    controller, runs, cancels, state: () => state, now: (value: number) => { now = value; },
    replaceConnection: () => { owner = { id: "session-2", hello: sampleHello("replacement") }; controller.synchronized(); },
    background: () => { active = false; controller.synchronized(); },
    epoch: (value: number) => controller.event({ type: "daemon", data: { type: "runtimeStatsChanged", data: { ...view.snapshot!.daemon.runtimeStats, downloadPolicyEpoch: value } } }),
  };
}

describe("主机会话绑定的诊断控制", () => {
  test("过期单次票据即使定时器未运行也不执行", async () => {
    const { controller, now, runs, cancels, state } = setup();
    await controller.snapshot();
    await controller.plan();
    now(60_000);
    await controller.run();
    expect(runs).toEqual([]);
    expect(cancels).toEqual(["ticket"]);
    expect(state().notice).toBe("webDiagExpired");
  });

  test("只接受目录检查，其他检查的票据作废，不展示确认", async () => {
    const s = setup({ plan: () => ({ ...PLAN, checks: ["directory", "direct"] }) });
    await s.controller.snapshot();
    await s.controller.plan();
    expect(s.cancels).toEqual(["ticket"]);
    expect(s.runs).toEqual([]);
    expect(s.state().plan).toBeUndefined();
  });

  test("旧会话的迟到计划不向新会话执行或撤销", async () => {
    const waiting = gate<DownloadDiagnosticPlan>();
    const s = setup({ plan: () => waiting.promise });
    await s.controller.snapshot();
    const request = s.controller.plan();
    s.replaceConnection();
    waiting.release(PLAN);
    await request;
    expect(s.cancels).toEqual([]);
    expect(s.runs).toEqual([]);
    expect(s.state().plan).toBeUndefined();
  });

  test("同一主机进入后台释放已确认前的票据", async () => {
    const s = setup();
    await s.controller.snapshot();
    await s.controller.plan();
    s.background();
    expect(s.cancels).toEqual(["ticket"]);
    expect(s.state().plan).toBeUndefined();
    await s.controller.run();
    expect(s.runs).toEqual([]);
  });

  test("A→B→A 仍撤销旧确认，不会再次执行原票据", async () => {
    const s = setup();
    await s.controller.snapshot();
    await s.controller.plan();
    s.epoch(1);
    s.epoch(0);
    await s.controller.run();
    expect(s.cancels).toEqual(["ticket"]);
    expect(s.runs).toEqual([]);
  });

  test("已运行时取消，迟到的成功也不得重新发布旧结果", async () => {
    const waiting = gate<DownloadDiagnosticReport>();
    const s = setup({ run: () => waiting.promise });
    await s.controller.snapshot();
    await s.controller.plan();
    const running = s.controller.run();
    await s.controller.cancel();
    waiting.release(REPORT);
    await running;
    expect(s.runs).toEqual(["ticket"]);
    expect(s.cancels).toEqual(["ticket"]);
    expect(s.state().report).toBeUndefined();
    expect(s.state().notice).toBe("webDiagCancelled");
  });

  test("撤销失败明确报告未知状态，不称已取消", async () => {
    const s = setup({ cancel: () => Promise.reject(new Error("disconnected")) });
    await s.controller.snapshot();
    await s.controller.plan();
    await s.controller.cancel();
    expect(s.state().notice).toBe("webDiagCancelFailed");
    expect(s.state().plan).toBeUndefined();
    expect(s.runs).toEqual([]);
  });
});
