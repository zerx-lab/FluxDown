// 一台主机上正在进行的传输：任务名单、合计，以及每个任务的实时速度。
// 名单随事件增量维护，不扫全表；只有整表替换时扫一次。
import { signal } from "nsh";
import { parseTimestampSecs } from "../shared/downloads";
import type { DaemonSnapshot, TaskDto } from "../shared/protocol";
import { SEEDING_STATUS, TASK_STATUS } from "../shared/protocol";
import { taskById } from "../shared/reducer";

/** 任务的实时速度（B/s）。协议的任务表没有速度，只有进度推送里有。 */
export interface TaskSpeed {
  download: number;
  upload: number;
}

export interface TransferTotals {
  /** 正在下载或准备的任务数。 */
  count: number;
  downloadBps: number;
  /** 含做种。 */
  uploadBps: number;
  downloadedBytes: number;
  /** 有任务大小未知时为 `null`。 */
  totalBytes: number | null;
  /** 大小未知或没有速度时为 `null`。 */
  etaSeconds: number | null;
}

const NO_TRANSFERS: TransferTotals = {
  count: 0,
  downloadBps: 0,
  uploadBps: 0,
  downloadedBytes: 0,
  totalBytes: null,
  etaSeconds: null,
};

/** 传输面板展示的状态：下载中与准备中（解析、校验、分配空间）。 */
const isTransferring = (task: TaskDto): boolean =>
  task.status === TASK_STATUS.downloading || task.status === TASK_STATUS.preparing;

const isSeeding = (task: { status: number; seedingStatus: number }): boolean =>
  task.status === TASK_STATUS.completed && task.seedingStatus === SEEDING_STATUS.seeding;

const byCreation = (left: TaskDto, right: TaskDto): number =>
  parseTimestampSecs(left.createdAt) - parseTimestampSecs(right.createdAt) ||
  (left.taskId < right.taskId ? -1 : 1);

interface ProgressSample {
  taskId: string;
  status: number;
  seedingStatus: number;
  speed: number;
  uploadSpeed: number;
}

export class Transfers {
  /** 正在传输的任务 id，按开始传输的先后；名单不变时不更新。 */
  readonly ids = signal<readonly string[]>([]);
  readonly totals = signal<TransferTotals>(NO_TRANSFERS);

  private readonly samples = new Map<string, TaskSpeed>();

  /** 此刻的速度，不建立依赖。 */
  speedOf(taskId: string): TaskSpeed | undefined {
    return this.samples.get(taskId);
  }

  sample(message: ProgressSample): void {
    const downloading = message.status === TASK_STATUS.downloading;
    this.samples.set(message.taskId, {
      download: downloading ? message.speed : 0,
      upload: downloading || isSeeding(message) ? message.uploadSpeed : 0,
    });
  }

  clearSamples(): void {
    this.samples.clear();
  }

  /** `touched` 是变过的任务；`null` = 整表换过。 */
  update(daemon: DaemonSnapshot, touched: ReadonlySet<string> | null): void {
    const before = this.ids();
    const kept = before.filter((id) => {
      const task = taskById(daemon.tasks, id);
      return task !== undefined && isTransferring(task);
    });
    const known = new Set(kept);
    const started: TaskDto[] = [];
    if (touched === null) {
      for (const task of daemon.tasks) if (isTransferring(task) && !known.has(task.taskId)) started.push(task);
    } else {
      for (const id of touched) {
        const task = known.has(id) ? undefined : taskById(daemon.tasks, id);
        if (task !== undefined && isTransferring(task)) started.push(task);
      }
    }
    if (kept.length !== before.length || started.length > 0) {
      this.ids.set([...kept, ...started.sort(byCreation).map((task) => task.taskId)]);
    }
    for (const id of [...this.samples.keys()]) {
      const task = taskById(daemon.tasks, id);
      if (task === undefined || !(isTransferring(task) || isSeeding(task))) this.samples.delete(id);
    }
    this.totals.set(this.sum(daemon));
  }

  private sum(daemon: DaemonSnapshot): TransferTotals {
    let downloadBps = 0;
    let uploadBps = 0;
    for (const speed of this.samples.values()) {
      downloadBps += speed.download;
      uploadBps += speed.upload;
    }
    // 刚收到快照、还没有进度推送时，用主机自己的统计。
    if (this.samples.size === 0) {
      downloadBps = daemon.runtimeStats.totalDownloadBps;
      uploadBps = daemon.runtimeStats.totalUploadBps;
    }
    const ids = this.ids();
    if (ids.length === 0) return uploadBps === 0 ? NO_TRANSFERS : { ...NO_TRANSFERS, uploadBps };

    let downloadedBytes = 0;
    let known = 0;
    let sized = true;
    for (const id of ids) {
      const task = taskById(daemon.tasks, id);
      if (task === undefined) continue;
      downloadedBytes += task.downloadedBytes;
      known += task.totalBytes;
      if (task.totalBytes <= 0) sized = false;
    }
    const totalBytes = sized ? known : null;
    return {
      count: ids.length,
      downloadBps,
      uploadBps,
      downloadedBytes,
      totalBytes,
      etaSeconds:
        totalBytes === null || downloadBps <= 0 ? null : Math.max(0, totalBytes - downloadedBytes) / downloadBps,
    };
  }
}
