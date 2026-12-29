import type { SessionRpc } from "../../store/rpc";
import { reviewProjection, type RpcState } from "../../shared/diagnostics";
import type { AgentEvent, DownloadDiagnosticPlan, DownloadDiagnosticReport, ServiceHello } from "../../shared/protocol";

type Calls = SessionRpc["agent"]["downloadDiagnostics"];
type Owner = { id: string; hello: ServiceHello };
type Source = { owner: Owner; view: RpcState };

export type DiagnosticState = {
  phase: "idle" | "loading" | "ready" | "planning" | "confirming" | "running" | "cancelling" | "failed";
  notice?: "webDiagFailed" | "webDiagExpired" | "webDiagCancelled" | "webDiagCancelFailed";
  report?: DownloadDiagnosticReport;
  plan?: DownloadDiagnosticPlan;
  received?: number;
};

const same = (a: Owner, b: Owner | null): boolean => b !== null && a.id === b.id && a.hello === b.hello;

/** 只在发出票据的同一会话上运行/撤销；过期、后台、离页、重连和每帧授权变化都使旧结果作废。 */
export class DiagnosticController {
  private state: DiagnosticState = { phase: "idle" };
  private owner: Owner | null = null;
  private revision = 0;
  private timer?: ReturnType<typeof setTimeout>;
  private deadline = 0;
  private disposed = false;
  private disposing?: Promise<boolean>;
  private readonly releases = new Set<Promise<boolean>>();
  private watcher: ((event: { service: "agent"; event: AgentEvent }) => boolean) | undefined;
  private readonly review;

  constructor(
    readonly taskId: string | undefined,
    private readonly calls: Calls,
    private readonly source: () => Source | null,
    private readonly connection: () => Owner | null,
    private readonly publish: (state: DiagnosticState) => void,
    private readonly now: () => number = () => performance.now(),
  ) {
    this.review = reviewProjection(taskId);
  }

  private update(state: DiagnosticState) {
    this.state = state;
    this.publish(state);
  }

  private live(revision: number): boolean {
    return !this.disposed && this.revision === revision && this.owner !== null && same(this.owner, this.source()?.owner ?? null);
  }

  private release(owner: Owner, ticket: string): Promise<boolean> {
    if (!same(owner, this.connection())) return Promise.resolve(false);
    const pending = this.calls.cancel({ ticket }).then(() => true, () => false);
    this.releases.add(pending);
    void pending.then(() => this.releases.delete(pending));
    return pending;
  }

  /** 慢到的新票据也必须释放；不可把它转送给新连接。 */
  private reset(notice?: DiagnosticState["notice"]): Promise<boolean> {
    const owner = this.owner;
    const plan = this.state.plan;
    const revision = ++this.revision;
    clearTimeout(this.timer);
    this.owner = null;
    this.watcher = undefined;
    const release = owner !== null && plan !== undefined;
    this.update({ phase: release ? "cancelling" : notice ? "failed" : "idle", notice });
    if (!release) return Promise.resolve(true);
    return this.release(owner!, plan!.ticket).then((ok) => {
      if (this.revision === revision && !this.disposed)
        this.update({ phase: ok ? (notice ? "failed" : "idle") : "failed", notice: ok ? notice : "webDiagCancelFailed" });
      return ok;
    });
  }

  synchronized(): void {
    if (this.owner !== null && !same(this.owner, this.source()?.owner ?? null)) void this.reset("webDiagFailed");
  }

  event(event: AgentEvent | null): void {
    if (this.owner !== null && (event === null || this.watcher?.({ service: "agent", event }))) void this.reset("webDiagFailed");
  }

  dispose(): Promise<boolean> {
    if (this.disposing) return this.disposing;
    this.disposed = true;
    this.disposing = Promise.all([this.reset(), ...this.releases]).then((results) => results.every(Boolean));
    return this.disposing;
  }

  private accept(report: DownloadDiagnosticReport) {
    const source = this.source();
    if (!source || report.taskId !== this.taskId || !report.reportId || !Array.isArray(report.findings) || report.findings.some((item) => !item || typeof item !== "object") || !Array.isArray(report.checks)) {
      void this.reset("webDiagFailed");
      return;
    }
    const context = this.review.select(source.view);
    if (!context) {
      void this.reset("webDiagFailed");
      return;
    }
    this.watcher = this.review.watch(context, source.view, report.findings);
    this.update({ phase: "ready", report, received: Date.now() });
  }

  async snapshot(): Promise<void> {
    const source = this.source();
    if (!source || this.disposed || !["idle", "ready", "failed"].includes(this.state.phase)) return;
    const context = this.review.select(source.view);
    if (!context) return;
    this.owner = source.owner;
    this.watcher = this.review.pending(context, source.view);
    const revision = ++this.revision;
    this.update({ phase: "loading" });
    try {
      const result = await this.calls.snapshot(this.taskId === undefined ? {} : { taskId: this.taskId });
      if (this.live(revision)) this.accept(result);
    } catch {
      if (this.live(revision)) await this.reset("webDiagFailed");
    }
  }

  async plan(): Promise<void> {
    const { report } = this.state;
    if (this.state.phase !== "ready" || !report?.checks.includes("directory") || !this.live(this.revision)) return;
    const owner = this.owner!;
    const revision = ++this.revision;
    this.deadline = this.now() + 60_000;
    this.update({ phase: "planning" });
    try {
      const plan = await this.calls.plan({ reportId: report.reportId, checks: ["directory"] });
      const valid = plan.checks?.length === 1 && plan.checks[0] === "directory" && !!plan.ticket &&
        typeof plan.target === "string" && plan.target.length !== 0 && !/[\p{Cc}\p{Cf}]/u.test(plan.target);
      if (!this.live(revision) || !valid || this.now() >= this.deadline) {
        const ok = !plan.ticket || await this.release(owner, plan.ticket);
        if (this.live(revision)) await this.reset(ok ? (valid ? "webDiagExpired" : "webDiagFailed") : "webDiagCancelFailed");
        return;
      }
      this.timer = setTimeout(() => void this.cancel("webDiagExpired"), Math.max(0, this.deadline - this.now()));
      this.update({ phase: "confirming", plan });
    } catch {
      if (this.live(revision)) await this.reset("webDiagFailed");
    }
  }

  /** 只有明确按下确认才发执行请求。页面仍须显示主机和准确目标路径。 */
  async run(): Promise<void> {
    const { plan } = this.state;
    if (this.state.phase !== "confirming" || !plan || !this.live(this.revision)) return;
    if (this.now() >= this.deadline) return this.cancel("webDiagExpired");
    clearTimeout(this.timer);
    const revision = ++this.revision;
    this.update({ phase: "running", plan });
    try {
      const result = await this.calls.run({ ticket: plan.ticket });
      if (this.live(revision)) this.accept(result);
    } catch {
      if (this.live(revision)) await this.reset("webDiagFailed");
    }
  }

  async cancel(notice: DiagnosticState["notice"] = "webDiagCancelled"): Promise<void> {
    if (this.state.plan && this.live(this.revision)) await this.reset(notice);
  }
}
