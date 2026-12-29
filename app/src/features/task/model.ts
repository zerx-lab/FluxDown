// 详情页头部的文案与判断：状态与补充、大号数字、大小、流线状态。
import { fmt, t } from "../../i18n";
import { type DownloadTaskView, percentLabel } from "../../shared/downloads";
import type { TaskRuntimeDto } from "../../shared/protocol";
import type { FlowState, TextTone, TileBadge } from "../../ui";

/** 只取界面用到的字段，便于单独测试。 */
export type HeroView = Pick<
  DownloadTaskView,
  | "state"
  | "preparing"
  | "errorMessage"
  | "fileMissing"
  | "duplicateDownload"
  | "sizeBytes"
  | "downloadedBytes"
  | "progress"
  | "completedAtSecs"
>;

type Fragments = Pick<TaskRuntimeDto, "hlsFragments"> | undefined;

/** 还没走完的任务才有进度可看。 */
export const inProgress = (view: Pick<HeroView, "state">): boolean => view.state !== "completed";

/** 已完成的比例；总大小未知时按分片数，都没有时为 null。 */
export function progressOf(view: Pick<HeroView, "sizeBytes" | "progress">, runtime: Fragments): number | null {
  if (view.sizeBytes > 0) return view.progress;
  const fragments = runtime?.hlsFragments;
  return fragments && fragments.total > 0 ? Math.min(1, fragments.written / fragments.total) : null;
}

export interface Metric {
  value: string;
  unit: string;
}

/** 没走完的任务的大号数字：百分比；算不出百分比时是已下载的大小；还没开始下载时为 null。 */
export function heroMetric(view: HeroView, runtime: Fragments): Metric | null {
  const progress = progressOf(view, runtime);
  if (progress !== null) return { value: percentLabel(progress).slice(0, -1), unit: "%" };
  return view.downloadedBytes > 0 || view.state === "downloading" ? fmt.bytesParts(view.downloadedBytes) : null;
}

/** 有进度可看：下载过一些、知道总大小，或正在取文件信息。什么都没下载就停下的任务没有。 */
export const hasProgress = (view: HeroView, runtime: Fragments): boolean =>
  inProgress(view) && (view.preparing || heroMetric(view, runtime) !== null);

/** 分段下面那条进度的一句话：下载中写走了多少、多快，停着时先写状态。 */
export function miniText(view: HeroView & Pick<DownloadTaskView, "speed">, runtime: Fragments): string {
  const metric = heroMetric(view, runtime);
  const amount = metric === null ? [] : [metric.unit === "%" ? `${metric.value}%` : `${metric.value} ${metric.unit}`];
  if (view.state === "downloading") return [...amount, fmt.speed(view.speed ?? 0)].join(" · ");
  return [statusText(view), ...amount].join(" · ");
}

/** 出错后在等自动重试：准备中，但还留着上次的原因（`store/verdict.ts`）。 */
export const awaitsRetry = (view: Pick<HeroView, "preparing" | "errorMessage">): boolean => view.preparing && view.errorMessage !== "";

/** 还没开始传输的任务在等什么。 */
export const pendingText = (view: Pick<HeroView, "preparing" | "errorMessage">): string =>
  t(awaitsRetry(view) ? "appTaskRetryWait" : view.preparing ? "statusPreparing" : "statusPending");

export function statusText(view: Pick<HeroView, "state" | "preparing" | "errorMessage" | "fileMissing" | "duplicateDownload">): string {
  switch (view.state) {
    case "pending":
      return pendingText(view);
    case "downloading":
      return t("statusDownloading");
    case "paused":
      return t("statusPaused");
    case "failed":
      return t("appTaskFailed");
    case "completed":
      if (view.fileMissing) return t("statusFileMissing");
      return t(view.duplicateDownload ? "statusDuplicateDownload" : "statusCompleted");
  }
}

export function statusTone(view: Pick<HeroView, "state" | "fileMissing">): TextTone {
  switch (view.state) {
    case "downloading":
      return "primary";
    case "failed":
      return "destructive";
    case "completed":
      return view.fileMissing ? "warning" : "success";
    default:
      return "default";
  }
}

/** 图标块上的角标；还在走或排队的任务没有。 */
export function tileBadge(view: Pick<HeroView, "state" | "fileMissing">): TileBadge | undefined {
  switch (view.state) {
    case "paused":
      return "paused";
    case "failed":
      return "error";
    case "completed":
      return view.fileMissing ? "error" : "success";
    default:
      return undefined;
  }
}

/** 状态后面的补充：已完成写「大小 · 完成时间」，排队写前面还有几个。`ahead` 不在排队时为 null。 */
export function stateNotes(view: HeroView, ahead: number | null, now?: number): string[] {
  if (view.state === "completed") {
    return [fmt.bytes(view.sizeBytes), ...(view.completedAtSecs > 0 ? [fmt.relative(view.completedAtSecs, now)] : [])];
  }
  if (view.state !== "pending" || view.preparing || ahead === null) return [];
  return [ahead === 0 ? t("appTaskQueueNext") : t("appTaskQueueAhead", { n: ahead })];
}

/** 进度条下面的「已下载 / 总大小」；还没有任何数据时为空串。 */
export function amountText(view: HeroView, runtime: Fragments): string {
  if (view.sizeBytes > 0) return `${fmt.bytes(view.downloadedBytes)} / ${fmt.bytes(view.sizeBytes)}`;
  const fragments = runtime?.hlsFragments;
  if (fragments && fragments.total > 0) {
    return `${fmt.bytes(view.downloadedBytes)} · ${t("appTaskFragments", { done: fragments.written, total: fragments.total })}`;
  }
  return view.downloadedBytes > 0 || view.state === "downloading" ? t("appTaskSizeUnknown") : "";
}

export function flowStateOf(view: Pick<HeroView, "state">): FlowState {
  switch (view.state) {
    case "downloading":
      return "running";
    case "pending":
      return "waiting";
    case "completed":
      return "done";
    default:
      return view.state;
  }
}
