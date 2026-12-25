// 新建下载测试的公共部分：能探测链接、按 `batchId` 只建一次任务的假主机。
import type { LaunchParams } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import { createFakeHost, type FakeHost } from "../../../bridge/fake/host";
import { sampleTask } from "../../../bridge/fake/samples";
import {
  type DaemonCreateTasksParams,
  type DaemonCreateTasksResult,
  type LinkProbeParams,
  type LinkProbeResult,
  MAIN_QUEUE_ID,
  METHOD,
  TASK_STATUS,
  type TaskDto,
  type TaskEditSnapshot,
} from "../../../shared/protocol";
import { openFixture, type ScreenOptions, type Shell } from "../../../shell/__tests__/harness";

export interface Opened extends Shell {
  /** 某台主机收到的建任务请求，缺省为本机。 */
  requests(hostId?: string): readonly DaemonCreateTasksParams[];
  /** 某台主机上新建出来的任务数，缺省为本机。 */
  made(hostId?: string): number;
}

export interface OpenOptions {
  params?: Partial<LaunchParams>;
  /** 打开应用之前剪贴板里的文字。 */
  clipboard?: string;
  probe?: (url: string) => Partial<LinkProbeResult>;
  /** 新任务建好时的状态，缺省为下载中。 */
  status?: number;
  before?: (fake: FakeHost) => void;
  open?: ScreenOptions;
}

export const LINK = "https://files.example/ubuntu.iso";
/** 要登录的文件，主机不带登录状态去查时的回答。 */
export const LOGIN_PAGE: Partial<LinkProbeResult> = { verdict: "notResource", fileName: "login.html", mime: "text/html", totalBytes: 2048 };
/** Android 的应用专属目录；样例主机的默认保存位置不在这里，所以平时不出现保存位置引导。 */
export const APP_DIR = "/storage/emulated/0/Android/data/com.fluxdown.app/files/Download";
const HOSTS = ["local", "nas"];

export async function openNewTask(options: OpenOptions = {}): Promise<Opened> {
  const fake = createFakeHost({ params: options.params });
  const requests = new Map<string, DaemonCreateTasksParams[]>();
  const made = new Map<string, number>();
  for (const hostId of HOSTS) {
    const received: DaemonCreateTasksParams[] = [];
    requests.set(hostId, received);
    completeHost(fake.core(hostId));
    installTasks(fake.core(hostId), options, received, () => made.set(hostId, (made.get(hostId) ?? 0) + 1));
  }
  if (options.clipboard !== undefined) await fake.handlers["clipboard.write"]!({ text: options.clipboard });
  options.before?.(fake);
  const shell = await openFixture(fake, "./fixtures/newtask.tsx", { height: 1600, clock: {}, ...options.open });
  return {
    ...shell,
    requests: (hostId = "local") => requests.get(hostId) ?? [],
    made: (hostId = "local") => made.get(hostId) ?? 0,
  };
}

/** 真实主机总有默认队列与输出格式的设置，样例里没有。 */
function completeHost(core: FakeCore): void {
  const { snapshot } = core;
  const { daemon } = snapshot;
  const main = { ...daemon.queues[0]!, queueId: MAIN_QUEUE_ID, name: "", position: 0 };
  const values = { ...daemon.config.values, media_output_container: "mp4" };
  core.replace({ ...snapshot, daemon: { ...daemon, queues: [main, ...daemon.queues], config: { ...daemon.config, values } } });
}

function installTasks(core: FakeCore, options: OpenOptions, received: DaemonCreateTasksParams[], onMade: () => void): void {
  const batches = new Map<string, DaemonCreateTasksResult>();
  let next = 0;
  core.respond(METHOD.DAEMON_TASK_CREATE_MANY, (raw) => {
    const params = raw as DaemonCreateTasksParams;
    received.push(params);
    const known = batches.get(params.batchId);
    if (known !== undefined) return known;
    const results = params.items.map((item) => {
      next += 1;
      onMade();
      const taskId = `new-${next}`;
      const status = params.common.startPaused ? TASK_STATUS.paused : (options.status ?? TASK_STATUS.downloading);
      core.daemon({ type: "taskChanged", data: sampleTask({ taskId, url: item.url, fileName: item.fileName, status }) });
      return { taskId };
    });
    batches.set(params.batchId, { results });
    return { results };
  });
  core.respond(METHOD.DAEMON_LINK_PROBE, (raw): LinkProbeResult => {
    const { url } = raw as LinkProbeParams;
    return { verdict: "resource", finalUrl: url, fileName: "", mime: "", totalBytes: 0, ...options.probe?.(url) };
  });
  core.respond(METHOD.DAEMON_TASK_PREFLIGHT_CREATE, () => ({ activeDuplicate: false, fileConflict: false }));
  core.respond(METHOD.DAEMON_TASK_EDIT_INFO, (raw) => editInfo(core.task((raw as { taskId: string }).taskId)));
  core.respond(METHOD.DAEMON_TASK_EDIT, () => ({ ok: true }));
}

function editInfo({ taskId, url, saveDir, fileName, proxyUrl }: TaskDto): TaskEditSnapshot {
  return {
    taskId,
    url,
    saveDir,
    fileName,
    proxyUrl,
    revision: "r1",
    segments: 8,
    properties: { downloadLimitBps: 0, userAgent: "", authRef: "", category: "", tags: [], scheduledAt: 0 },
    headers: {},
    cookiesConfigured: false,
    capabilities: { request: true, proxy: true, storage: true, rename: true, segments: true, schedule: true },
  };
}

/** 点底部栏的「新建下载」，等面板出现；`label` 是当前语言里它的名称。 */
export async function openSheet({ app }: Shell, label = "新建下载"): Promise<void> {
  await app.press(`role:button[${label}]`);
  await app.waitFor("id:new-input");
}

/** 打开面板并粘贴 `text`，等识别与查询走完。 */
export async function openWith(text: string, options: OpenOptions = {}): Promise<Opened> {
  const opened = await openNewTask(options);
  await openSheet(opened);
  await opened.app.paste("id:new-input", { text });
  await settle(opened);
  return opened;
}

/** 面板完全收起。 */
export const sheetGone = ({ app }: Shell): Promise<void> => app.waitFor("id:new-task-sheet", { state: "gone" });

/** 停止输入之后，防抖的识别与查询都走完。 */
export const settle = ({ app }: Shell): Promise<void> => app.clock!.runFor(1500);
