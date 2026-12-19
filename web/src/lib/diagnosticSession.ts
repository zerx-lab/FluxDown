import { rpc, rpcStore } from './rpc'
import type { DownloadDiagnosticCheck, DownloadDiagnosticPlan, DownloadDiagnosticReport } from './rpc'

export interface DiagnosticState {
  report?: DownloadDiagnosticReport
  received?: number
  phase: 'loading' | 'ready' | 'planning' | 'confirming' | 'running' | 'cancelling' | 'retrying' | 'failed'
  plan?: DownloadDiagnosticPlan
  notice?: string
}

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
    this.update({ ...this.state, phase: 'planning', notice: undefined })
    // Count transport time against the host's 60s ticket lifetime, even if timers are throttled.
    this.deadline = performance.now() + 60_000
    try {
      const plan = await rpc.agent.downloadDiagnostics.plan({ reportId: report.reportId, checks: [check] })
      if (!this.live(sequence) || plan.checks.length !== 1 || plan.checks[0] !== check || !plan.ticket || !plan.target) {
        if (plan.ticket) await this.release(plan.ticket)
        if (this.live(sequence)) this.update({ ...this.state, phase: 'failed', notice: 'webDiagFailed' })
        return
      }
      this.timer = setTimeout(() => void this.cancel('webDiagExpired'), this.deadline - performance.now())
      this.update({ ...this.state, phase: 'confirming', plan })
    } catch {
      if (this.live(sequence)) this.update({ ...this.state, phase: 'failed', notice: 'webDiagFailed' })
    }
  }

  async run() {
    const { plan } = this.state
    if (!this.live(this.sequence) || this.state.phase !== 'confirming' || !plan) return
    if (performance.now() >= this.deadline) return this.cancel('webDiagExpired')
    clearTimeout(this.timer)
    const sequence = ++this.sequence
    this.update({ ...this.state, phase: 'running' })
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
    this.update({ ...this.state, phase: 'cancelling', plan: undefined })
    const cancelled = await this.release(plan.ticket)
    if (!this.live(sequence)) return
    const failed = notice === 'webDiagFailed' || !cancelled
    this.update({ ...this.state, phase: failed ? 'failed' : 'ready', notice: cancelled || notice === 'webDiagFailed' ? notice : 'webDiagCancelFailed' })
  }

  async retry() {
    if (!this.taskId || !this.live(this.sequence) || this.state.phase !== 'ready') return
    const sequence = ++this.sequence
    this.update({ ...this.state, phase: 'retrying' })
    try {
      await rpc.daemon.task.resume({ taskId: this.taskId })
      if (this.live(sequence)) await this.snapshot()
    } catch {
      if (this.live(sequence)) this.update({ ...this.state, phase: 'failed', notice: 'webDiagFailed' })
    }
  }
}
