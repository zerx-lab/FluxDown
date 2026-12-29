// 假外壳的样例数据：真实协议形状的快照，覆盖每种任务状态。
import type {
  AgentSnapshot,
  LinkDeviceInfo,
  QueueDto,
  SelectionRequestDto,
  ServiceHello,
  TaskDto,
  TaskDtoWire,
  TaskRuntimeDto,
  TaskSpeedHistoryDto,
} from "../../shared/protocol";
import { EMPTY_ASSISTANT_STATE, PROTOCOL_VERSION, SEEDING_STATUS, TASK_STATUS } from "../../shared/protocol";
import { normalizeTask } from "../../shared/reducer";
import { sampleRssSource } from "./rssSamples";

export const MIB = 1024 * 1024;
export const GIB = 1024 * MIB;
const HOUR = 3600;
const DAY = 24 * HOUR;

export interface SampleOptions {
  /** 样例的「现在」，Unix 毫秒。 */
  now: number;
  /** `store` 版不含任何 BT 内容。 */
  flavor: "full" | "store";
  /** 主机上的下载目录。 */
  saveDir: string;
}

export function sampleHello(instanceId: string): ServiceHello {
  return {
    role: "agent",
    serviceName: "fluxdown-agent",
    serviceVersion: "0.9.0",
    protocolVersion: PROTOCOL_VERSION,
    instanceId,
    capabilities: [],
  };
}

/** 一个任务的必填字段加改动，其余取协议默认值。 */
export function sampleTask(patch: Partial<TaskDtoWire> & { taskId: string }): TaskDto {
  return normalizeTask({
    url: `https://download.example.com/${patch.taskId}`,
    fileName: patch.taskId,
    saveDir: "/storage/emulated/0/Download",
    status: TASK_STATUS.pending,
    downloadedBytes: 0,
    totalBytes: 0,
    createdAt: "0",
    ...patch,
  });
}

/**
 * 样例的时刻，秒数写成协议的字符串。`today` 总在今天：凌晨时按今天已过的时间等比收近，先后不变，
 * 不然刚过零点「今天」一组会空掉。`later` 是在那之后又过了几秒。
 */
function timesOf(nowMs: number) {
  const now = Math.floor(nowMs / 1000);
  const midnight = Math.floor(new Date(nowMs).setHours(0, 0, 0, 0) / 1000);
  const pace = Math.min(1, (now - midnight) / (6 * HOUR));
  return {
    today: (secondsAgo: number, later = 0): string => String(Math.min(now, now - Math.floor(secondsAgo * pace) + later)),
    yesterday: (later = 0): string => String(midnight - 11 * HOUR + later),
    before: (secondsAgo: number): string => String(now - secondsAgo),
  };
}

function sampleTasks(options: SampleOptions): TaskDto[] {
  const { today, yesterday, before } = timesOf(options.now);
  const make = (patch: Partial<TaskDtoWire> & { taskId: string }): TaskDto =>
    sampleTask({ saveDir: options.saveDir, ...patch });

  const tasks = [
    make({
      taskId: "t-iso",
      url: "https://releases.example.org/desktop/ubuntu-26.04-desktop-arm64.iso",
      fileName: "ubuntu-26.04-desktop-arm64.iso",
      status: TASK_STATUS.downloading,
      downloadedBytes: 2.1 * GIB,
      totalBytes: 4.6 * GIB,
      createdAt: today(9 * 60),
      queueOrder: 1,
    }),
    make({
      taskId: "t-stream",
      url: "https://media.example.net/live/keynote/master.m3u8",
      fileName: "2026 年度发布会主会场完整录像（简体中文字幕）.mp4",
      status: TASK_STATUS.downloading,
      downloadedBytes: 312 * MIB,
      createdAt: today(4 * 60),
      queueOrder: 2,
    }),
    make({
      taskId: "t-preparing",
      url: "https://cdn.example.com/files/a81f0c",
      fileName: "a81f0c",
      status: TASK_STATUS.preparing,
      createdAt: today(8),
      queueOrder: 3,
    }),
    make({
      taskId: "t-paused",
      url: "https://data.example.edu/archive/dataset-2026-q3.tar.zst",
      fileName: "dataset-2026-q3.tar.zst",
      status: TASK_STATUS.paused,
      downloadedBytes: 640 * MIB,
      totalBytes: 1.5 * GIB,
      createdAt: today(2 * HOUR),
      queueId: "q-night",
    }),
    make({
      taskId: "t-failed",
      url: "https://vendor.example.com/firmware/update-3.2.bin",
      fileName: "update-3.2.bin",
      status: TASK_STATUS.error,
      downloadedBytes: 12 * MIB,
      totalBytes: 88 * MIB,
      errorMessage: "HTTP 403 Forbidden",
      createdAt: today(3 * HOUR),
    }),
    make({
      taskId: "t-photo",
      url: "https://images.example.com/2026/aurora-over-tromso.jpg",
      fileName: "aurora-over-tromso.jpg",
      status: TASK_STATUS.completed,
      downloadedBytes: 18 * MIB,
      totalBytes: 18 * MIB,
      createdAt: today(HOUR),
      completedAt: today(HOUR, 20),
    }),
    make({
      taskId: "t-long",
      url: "https://files.example.com/reports/long",
      fileName:
        "2026-Q3-International-Market-Research-Report-with-Regional-Appendices-and-Methodology-Notes-Final-Revised.pdf",
      status: TASK_STATUS.completed,
      downloadedBytes: 42 * MIB,
      totalBytes: 42 * MIB,
      createdAt: yesterday(),
      completedAt: yesterday(HOUR),
    }),
    make({
      taskId: "t-noext",
      url: "https://files.example.com/LICENSE",
      fileName: "LICENSE",
      status: TASK_STATUS.completed,
      createdAt: before(9 * DAY),
      completedAt: before(9 * DAY),
    }),
    make({
      taskId: "t-missing",
      url: "https://files.example.com/installer.apk",
      fileName: "installer.apk",
      status: TASK_STATUS.completed,
      downloadedBytes: 71 * MIB,
      totalBytes: 71 * MIB,
      createdAt: before(40 * DAY),
      completedAt: before(40 * DAY),
      fileMissing: true,
    }),
    ...["IMG_0412.jpg", "IMG_0413.jpg", "VID_0414.mov"].map((fileName, index) =>
      make({
        taskId: `t-group-${index + 1}`,
        url: `https://share.example.com/s/trip/${fileName}`,
        fileName,
        saveDir: `${options.saveDir}/旅行照片`,
        groupId: "g-trip",
        status: index === 2 ? TASK_STATUS.paused : TASK_STATUS.completed,
        downloadedBytes: index === 2 ? 120 * MIB : 6 * MIB,
        totalBytes: index === 2 ? 410 * MIB : 6 * MIB,
        createdAt: today(5 * HOUR),
        completedAt: index === 2 ? "" : today(5 * HOUR, 30),
      }),
    ),
  ];
  if (options.flavor === "full") {
    tasks.push(
      make({
        taskId: "t-seed",
        url: "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a",
        fileName: "debian-13.2.0-arm64-DVD",
        status: TASK_STATUS.completed,
        downloadedBytes: 3.7 * GIB,
        totalBytes: 3.7 * GIB,
        createdAt: before(2 * DAY),
        completedAt: before(2 * DAY - 2 * HOUR),
        uploadedBytes: 1.9 * GIB,
        seedingStatus: SEEDING_STATUS.seeding,
        seedingTimeSecs: 2 * DAY - 2 * HOUR,
        isDirectory: true,
      }),
    );
  }
  return tasks;
}

/** 八段并行的运行采样；`total` 为 0（大小未知）时没有分段。 */
export function sampleRuntime(taskId: string, downloaded: number, total: number, now: number, sequence: number): TaskRuntimeDto {
  const lanes = total > 0 ? 8 : 0;
  const size = lanes > 0 ? Math.ceil(total / lanes) : 0;
  const share = total > 0 ? downloaded / total : 0;
  return {
    taskId,
    sampledAtMs: now,
    sampleSequence: sequence,
    activeTransfers: lanes > 0 ? lanes : 4,
    connectedPeers: null,
    parallelismLimit: 16,
    totalBytes: total,
    segments: Array.from({ length: lanes }, (_, index) => {
      const startByte = index * size;
      const endByte = Math.min(total, startByte + size) - 1;
      const length = endByte - startByte + 1;
      // 各段快慢不一，合计仍等于已下载字节。
      const skew = 1 + (index % 2 === 0 ? 0.12 : -0.12);
      const downloadedBytes = share >= 1 ? length : Math.min(length, Math.round(length * share * skew));
      return { index, startByte, endByte, downloadedBytes, active: downloadedBytes < length };
    }),
  };
}

function sampleQueue(queueId: string, name: string, position: number): QueueDto {
  return {
    queueId,
    name,
    speedLimitKbps: 0,
    uploadLimitKbps: 0,
    maxConcurrent: 0,
    defaultSaveDir: "",
    position,
    defaultSegments: 0,
    defaultUserAgent: "",
    isRunning: true,
    scheduleEnabled: false,
    scheduleStart: "",
    scheduleStop: "",
    scheduleDays: 127,
  };
}

/** 整个下载过程的速度：起步爬升，之后在平均值附近起伏。没下载过的任务没有记录。 */
export function sampleSpeedHistory({ taskId, downloadedBytes }: TaskDto, average: number): TaskSpeedHistoryDto | null {
  if (downloadedBytes === 0) return null;
  const activeSecs = Math.max(2, Math.round(downloadedBytes / average));
  const bucketSecs = 2 ** Math.max(0, Math.ceil(Math.log2(activeSecs / 240)));
  const samples = Array.from({ length: Math.ceil(activeSecs / bucketSecs) }, (_, index) =>
    Math.round(average * Math.min(1, (index + 1) / 4) * (1 + 0.16 * Math.sin(index / 3) + 0.08 * Math.sin(index * 1.7))),
  );
  return { taskId, bucketSecs, samples, activeSecs, transferredBytes: downloadedBytes, peakBps: Math.max(...samples) };
}

/** 一条等待用户选择画质的请求；没有自动决定的时限。 */
export function sampleSelection(taskId: string): SelectionRequestDto {
  return {
    requestId: `sel-${taskId}`,
    taskId,
    kind: {
      type: "hls",
      options: [
        { index: 0, bandwidth: 5_800_000, width: 1920, height: 1080 },
        { index: 1, bandwidth: 2_600_000, width: 1280, height: 720 },
      ],
    },
    defaultChoice: { kind: "hls", index: 0 },
    deadlineUnixMs: Number.MAX_SAFE_INTEGER,
  };
}

function sampleLinkedDevices(now: number): LinkDeviceInfo[] {
  return [
    {
      fingerprint: "7f3a91c2",
      name: "客厅电脑",
      platform: "windows",
      online: true,
      pairedAt: Math.floor(now / 1000) - 30 * DAY,
      lastSeenAt: Math.floor(now / 1000) - 30,
      appVersion: "0.9.0",
      controllable: true,
      grantsControl: false,
      revoked: false,
    },
  ];
}

/** 一台主机的完整快照。 */
export function sampleSnapshot(options: SampleOptions): AgentSnapshot {
  const tasks = sampleTasks(options);
  const active = tasks.filter((task) => task.status === TASK_STATUS.downloading);
  return {
    daemon: {
      taskRuntime: Object.fromEntries(
        active.map((task) => [
          task.taskId,
          sampleRuntime(task.taskId, task.downloadedBytes, task.totalBytes, options.now, 1),
        ]),
      ),
      tasks,
      queues: [sampleQueue("q-night", "夜间", 1)],
      queuePositions: tasks
        .filter((task) => task.queueOrder > 0)
        .map((task, index) => ({ taskId: task.taskId, position: index + 1, order: task.queueOrder })),
      groups: [
        {
          groupId: "g-trip",
          name: "旅行照片",
          sourceUrl: "https://share.example.com/s/trip",
          saveDir: `${options.saveDir}/旅行照片`,
          createdAt: timesOf(options.now).today(5 * HOUR),
        },
      ],
      config: { revision: 1, values: { default_save_dir: options.saveDir, max_concurrent_tasks: "5" } },
      rssSources: [sampleRssSource(options.now)],
      rssItemRevisions: { "rss-releases": 1 },
      plugins: [],
      components: [],
      webhookDeliveries: [],
      priority: [],
      runtimeStats: {
        activeTasks: active.length,
        pendingTasks: 1,
        totalDownloadBps: 0,
        totalUploadBps: 0,
        diskFreeBytes: 64 * GIB,
        saveDir: options.saveDir,
        retryPendingTasks: 0,
        localWorkCount: 0,
      },
      pendingSelections: [],
    },
    daemonConnected: true,
    session: null,
    sync: { enabled: false, revision: 0, dirtyKeys: [], lastError: null },
    cloudConnection: { state: "disconnected" },
    update: {
      phase: "idle",
      currentVersion: "0.9.0",
      channel: "stable",
      latestVersion: "",
      hasUpdate: false,
      installKind: "unknown",
      assetName: "",
      assetSize: 0,
      downloadedBytes: 0,
      installPending: false,
      downloadUrl: "",
      releasePageUrl: "",
      notes: [],
      errorDetail: "",
      checkedAtMs: 0,
    },
    preferences: { revision: 1, values: {} },
    gateway: {
      takeoverEnabled: true,
      jsonrpcEnabled: false,
      apiEnabled: false,
      mcpEnabled: false,
      corsEnabled: false,
      userTokenConfigured: false,
      port: 17800,
      portEditable: true,
      lanEnabled: false,
      lanActive: false,
    },
    cloudDevices: [],
    linkedDevices: sampleLinkedDevices(options.now),
    remoteTasks: [],
    pendingCaptures: [],
    linkPairingRequests: [],
    linkDiscovered: [],
    shell: { trayAvailable: false, trayUnavailableReason: null, resident: true },
    power: { armedDelaySecs: null, countdownRemainingSecs: null },
    assistant: EMPTY_ASSISTANT_STATE,
  };
}
