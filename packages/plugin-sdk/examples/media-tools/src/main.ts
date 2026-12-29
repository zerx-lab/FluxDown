// 常驻脚本：转换已完成的任务、解析网页，进度存在内存里由界面读取。
// 命令与界面调用必须在 30 秒内返回，所以转换和解析都不等待，跑完再更新状态并弹通知。
import { defineMain } from "fluxdown-plugin-sdk/runtime";
import { asPath, codecsOf, convertArgs, convertError, fileNameOf, formatLabel, isMedia, lastLine, outputName, pickFormats, type RawFormat } from "./formats";
import type { FinishedMedia, Job, Lookup, Progress, State, Target } from "./shared";

const COMPLETED = 3;
/** 排队、下载中、准备中。 */
const ACTIVE = [0, 1, 5];
const MAX_JOBS = 20;
/** 主机一次最多给 5000 个任务，更多时必须分页。 */
const PAGE = 1000;

const reason = (error: unknown): string => (error instanceof Error ? error.message : String(error));

defineMain((flux) => {
  let jobs: Job[] = [];
  let nextJob = 1;
  let lookup: Lookup | null = null;
  let found: RawFormat[] = [];
  const downloads = new Set<string>();
  /** 正在写的文件（完整路径）→ 哪个任务在写。 */
  const converting = new Map<string, string>();
  /** 没转完留下半个文件的次数。重试换个文件名，从不覆盖：那个名字下可能已经是用户自己的文件。 */
  const leftovers = new Map<string, number>();
  /** 半个文件按媒体格式打不开，所以当成原始数据读。 */
  const exists = async (taskId: string, name: string): Promise<boolean> =>
    (await flux.ffprobe!.run({ taskId, args: ["-v", "error", "-f", "data", asPath(name)] })).code === 0;

  async function convert(taskId: string, folder: string, source: string, target: Target): Promise<void> {
    const key = `${taskId}/${target}`;
    const output = outputName(source, target, leftovers.get(key));
    const path = `${folder}/${output}`;
    const writer = converting.get(path);
    // 连点两次：前一次还在写。
    if (writer === taskId) return;
    if (writer === undefined) converting.set(path, taskId);
    const job: Job = { id: nextJob++, source, output, state: "running", message: "" };
    jobs = [job, ...jobs].slice(0, MAX_JOBS);
    try {
      if (writer !== undefined) throw new Error(`File '${output}' already exists.`);
      const probe = await flux.ffprobe!.run({
        taskId,
        args: ["-v", "error", "-print_format", "json", "-show_streams", asPath(source)],
      });
      if (probe.code !== 0) throw new Error(lastLine(probe.stderr));
      const result = await flux.ffmpeg!.run({
        taskId,
        args: ["-hide_banner", "-loglevel", "error", ...convertArgs(source, output, target, codecsOf(probe.stdout))],
        timeoutMs: 1_800_000,
      });
      const failure = convertError(result);
      if (failure !== null) {
        const skipped = failure.endsWith("already exists.");
        if (!skipped && (await exists(taskId, output))) leftovers.set(key, (leftovers.get(key) ?? 0) + 1);
        throw new Error(failure);
      }
      // 不用 recordArtifact 登记：这是用户要的成品，「删除任务和文件」时不应一起删掉。
      job.state = "done";
      flux.ui.toast("success", job.output);
    } catch (error) {
      job.state = "failed";
      job.message = reason(error);
      flux.ui.toast("error", `${job.output}: ${job.message}`);
    } finally {
      if (writer === undefined) converting.delete(path);
    }
  }

  async function start(taskIds: string[], target: Target): Promise<void> {
    for (const taskId of taskIds) {
      const task = await flux.tasks!.get(taskId);
      void convert(taskId, String(task.saveDir), String(task.fileName), target);
    }
  }

  async function look(url: string): Promise<void> {
    const current: Lookup = { state: "running", url, title: "", formats: [], message: "" };
    lookup = current;
    try {
      const result = await flux.ytdlp!.run({ args: ["-J", "--no-playlist", "--no-warnings", url], timeoutMs: 180_000 });
      if (result.code !== 0) throw new Error(result.timedOut ? "timeout" : lastLine(result.stderr));
      if (result.truncatedStdout) throw new Error("too much data");
      const info = JSON.parse(result.stdout) as RawFormat & { title?: string; formats?: RawFormat[] };
      const formats = pickFormats(info.formats ?? [info]);
      // 等待期间又查了别的链接：这次的结果作废。
      if (lookup !== current) return;
      found = formats;
      current.title = info.title ?? url;
      current.formats = formats.map((format) => ({ id: format.format_id, label: formatLabel(format) }));
      current.state = "done";
    } catch (error) {
      current.state = "failed";
      current.message = reason(error);
    }
  }

  async function finishedMedia(): Promise<FinishedMedia[]> {
    const tasks: Record<string, unknown>[] = [];
    for (;;) {
      const cursor = tasks.at(-1)?.taskId;
      const page = await flux.tasks!.list({ limit: PAGE, ...(cursor === undefined ? {} : { cursor: String(cursor) }) });
      tasks.push(...page);
      if (page.length < PAGE) break;
    }
    return tasks
      .filter((task) => task.status === COMPLETED && !task.fileMissing && !task.isDirectory && isMedia(String(task.fileName)))
      .sort((a, b) => String(b.completedAt).localeCompare(String(a.completedAt)))
      .slice(0, 20)
      .map((task) => ({ taskId: String(task.taskId), name: String(task.fileName) }));
  }

  // 逐个核对任务而不是等事件：暂停和删除任务时没有事件。
  async function progress(): Promise<Progress> {
    for (const taskId of [...downloads]) {
      const task = await flux.tasks!.get(taskId).catch(() => null);
      if (!ACTIVE.includes(Number(task?.status))) downloads.delete(taskId);
    }
    return { jobs, lookup, downloads: downloads.size };
  }

  flux.commands.register("to-mp3", ({ taskIds }) => start(taskIds, "mp3"));
  flux.commands.register("to-mp4", ({ taskIds }) => start(taskIds, "mp4"));

  flux.rpc.handle("state", async (): Promise<State> => {
    const [ffmpeg, ytdlp, media] = await Promise.all([flux.ffmpeg!.available(), flux.ytdlp!.available(), finishedMedia()]);
    return { ffmpeg: ffmpeg.available, ytdlp: ytdlp.available, media, ...(await progress()) };
  });
  flux.rpc.handle("progress", progress);
  flux.rpc.handle("convert", (args) => {
    const { taskId, target } = args as { taskId: string; target: Target };
    return start([taskId], target);
  });
  flux.rpc.handle("look", (url) => {
    void look(String(url));
  });
  flux.rpc.handle("download", async (id) => {
    const format = found.find((item) => item.format_id === id);
    if (!format?.url || lookup === null) throw new Error("expired");
    const { "User-Agent": userAgent, Referer: referrer, ...headers } = format.http_headers ?? {};
    const { taskId } = await flux.tasks!.create({
      request: { url: format.url, fileName: fileNameOf(lookup.title, format.ext ?? "mp4"), userAgent, referrer, headers },
    });
    downloads.add(taskId);
    return taskId;
  });
});
