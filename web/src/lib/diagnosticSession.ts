import { rpc, RpcError, rpcStore } from './rpc'
import type { DownloadDiagnosticCheck, DownloadDiagnosticPlan, DownloadDiagnosticReport } from './rpc'

// A failed plan must expose quick diagnosis, never a stale report whose actions no longer work.
export type DiagnosticState = { notice?: string } & (
  | { phase: 'ready'; report: DownloadDiagnosticReport; received: number; plan?: never }
  | { phase: 'confirming' | 'running'; plan: DownloadDiagnosticPlan; report?: never; received?: never }
  | { phase: 'loading' | 'ready' | 'planning' | 'cancelling' | 'failed'; plan?: never; report?: never; received?: never }
)

/** One owner per scope revision. Never transfer a ticket to another websocket. */
export class DiagnosticSession {
  private readonly hello = rpcStore.peek().hello
  private state: DiagnosticState = { phase: 'loading' }
  private sequence = 0
  private deadline = 0
  private timer?: ReturnType<typeof setTimeout>
  private disposed = false

  constructor(
    private readonly taskId: string | undefined,
    private readonly current: () => boolean,
    private readonly publish: (state: DiagnosticState) => void,
  ) {}

  private live(sequence: number) {
    const { hello, connection } = rpcStore.peek()
    return !this.disposed && this.sequence === sequence && this.hello === hello && connection.phase === 'ready' && this.current()
  }

  owns(report: DownloadDiagnosticReport) {
    return this.state.phase === 'ready' && this.state.report === report && this.live(this.sequence)
  }

  private update(state: DiagnosticState) {
    this.state = state
    this.publish(state)
  }

  private async release(ticket: string) {
    const { hello, connection } = rpcStore.peek()
    if (hello !== this.hello || connection.phase !== 'ready') return false
    try {
      await rpc.agent.downloadDiagnostics.cancel({ ticket })
      return true
    } catch {
      return false
    }
  }

  dispose() {
    if (this.disposed) return
    this.disposed = true
    clearTimeout(this.timer)
    if (this.state.plan) void this.release(this.state.plan.ticket)
  }

  private accept(report: DownloadDiagnosticReport) {
    if (report.taskId !== this.taskId || !report.reportId) {
      this.update({ phase: 'failed', notice: 'webDiagFailed' })
      return
    }
    this.update({ report, received: Date.now(), phase: 'ready' })
  }

  async snapshot() {
    if (!this.live(this.sequence) || this.state.plan) return
    const sequence = ++this.sequence
    this.update({ phase: 'loading' })
    try {
      const report = await rpc.agent.downloadDiagnostics.snapshot({ taskId: this.taskId })
      if (this.live(sequence)) this.accept(report)
    } catch {
      if (this.live(sequence)) this.update({ phase: 'failed', notice: 'webDiagFailed' })
    }
  }

  async plan(check: DownloadDiagnosticCheck) {
    const { report } = this.state
    if (!this.live(this.sequence) || this.state.phase !== 'ready' || !report?.checks.includes(check)) return
    const sequence = ++this.sequence
    this.update({ phase: 'planning' })
    // Count transport time against the host's 60s ticket lifetime, even if timers are throttled.
    this.deadline = performance.now() + 60_000
    try {
      const plan = await rpc.agent.downloadDiagnostics.plan({ reportId: report.reportId, checks: [check] })
      if (!this.live(sequence) || plan.checks.length !== 1 || plan.checks[0] !== check || !plan.ticket || !plan.target) {
        if (plan.ticket) await this.release(plan.ticket)
        if (this.live(sequence)) this.update({ phase: 'failed', notice: 'webDiagFailed' })
        return
      }
      this.timer = setTimeout(() => void this.cancel('webDiagExpired'), this.deadline - performance.now())
      this.update({ phase: 'confirming', plan })
    } catch (error) {
      if (!this.live(sequence)) return
      const inaccessible = check === 'directory' && error instanceof RpcError &&
        error.appCode === 'unavailable' && error.reason === 'saveDirUnavailable'
      this.update({ phase: 'failed', notice: inaccessible ? 'diagDirectoryUnavailable' : 'webDiagFailed' })
    }
  }

  async run() {
    const { plan } = this.state
    if (!this.live(this.sequence) || this.state.phase !== 'confirming' || !plan) return
    if (performance.now() >= this.deadline) return this.cancel('webDiagExpired')
    clearTimeout(this.timer)
    const sequence = ++this.sequence
    this.update({ phase: 'running', plan })
    try {
      const report = await rpc.agent.downloadDiagnostics.run({ ticket: plan.ticket })
      if (this.live(sequence)) this.accept(report)
    } catch {
      if (this.live(sequence)) await this.cancel('webDiagFailed')
    }
  }

  async cancel(notice = 'webDiagCancelled') {
    const { plan } = this.state
    if (!plan || !this.live(this.sequence)) return
    clearTimeout(this.timer)
    const sequence = ++this.sequence
    this.update({ phase: 'cancelling' })
    const cancelled = await this.release(plan.ticket)
    if (!this.live(sequence)) return
    const failed = notice === 'webDiagFailed' || !cancelled
    this.update({ phase: failed ? 'failed' : 'ready', notice: cancelled || notice === 'webDiagFailed' ? notice : 'webDiagCancelFailed' })
  }
}
