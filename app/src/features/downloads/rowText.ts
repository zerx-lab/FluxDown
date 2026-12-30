// 列表行里的次信息。大小写法、时间写法与失败原因集中在这里。
import { fmt, t } from "../../i18n";
import type { DownloadTaskView } from "../../shared/downloads";
import { isRecording, sourceSite } from "../../shared/downloads";
import type { TaskRuntimeDto } from "../../shared/protocol";
import { session } from "../../store";
import { receivers } from "../remote/device";
import { explainFailure } from "../task/failure";
import { pendingText } from "../task/model";
import { nameOrLink } from "../task/name";
import { deviceName } from "./filters";

const DAY = 24 * 60 * 60;

const join = (parts: readonly (string | null | undefined)[]): string => parts.filter(Boolean).join(" · ");

export const displayName = (view: DownloadTaskView): string => nameOrLink(view.name, view.url);

/** 「2.1 / 4.6 GB」：单位相同只写一次。还没有数据时只写总大小；总大小未知时只写已下载的。 */
function amount({ downloadedBytes, sizeBytes }: DownloadTaskView): string {
  if (sizeBytes <= 0) return downloadedBytes > 0 ? fmt.bytes(downloadedBytes) : "";
  if (downloadedBytes <= 0) return fmt.bytes(sizeBytes);
  const done = fmt.bytesParts(downloadedBytes);
  const total = fmt.bytesParts(sizeBytes);
  return `${done.unit === total.unit ? done.value : fmt.bytes(downloadedBytes)} / ${fmt.bytes(sizeBytes)}`;
}

/** 0–1；大小未知时按分片数，都没有时为 `null`。 */
export function progressOf(view: DownloadTaskView, runtime: TaskRuntimeDto | undefined): number | null {
  if (view.sizeBytes > 0) return view.progress;
  const parts = runtime?.hlsFragments;
  return parts && parts.total > 0 ? Math.min(1, parts.written / parts.total) : null;
}

/** 传输面板里的一行：「2.1 / 4.6 GB · 8.2 MB/s · 3 分钟」。 */
export function transferLine(view: DownloadTaskView, runtime: TaskRuntimeDto | undefined): string {
  if (view.state === "completed") return join([t("statusCompleted"), fmt.bytes(Math.max(view.sizeBytes, view.downloadedBytes))]);
  const parts = view.sizeBytes <= 0 ? runtime?.hlsFragments : null;
  const size = parts ? t("appTaskFragments", { done: parts.written, total: parts.total }) : amount(view);
  if (isRecording(view)) return join([t("liveRecording"), amount(view), view.speed === null ? null : fmt.speed(view.speed)]);
  if (view.state !== "downloading") return join([pendingText(view), size]);
  return join([
    size,
    view.speed === null ? null : fmt.speed(view.speed),
    // 断线后速度停在最后一次的数值，剩余时间已经不准。
    view.etaSeconds === null || session.readonly() ? null : fmt.eta(view.etaSeconds),
  ]);
}

/** 今天的写时刻；按日期分组时昨天的也写时刻，日期已经在标题上。其余写日期。 */
export function finishedAt(seconds: number, datedHeaders: boolean, now: Date = new Date()): string {
  if (seconds <= 0) return "";
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime() / 1000;
  const clockFrom = datedHeaders ? today - DAY : today;
  return seconds >= clockFrom ? fmt.dateTime(seconds).slice(11, 16) : fmt.shortDate(seconds, now);
}

/** 失败的原因，与详情页同一套说法。列表里不查存储卡：每行问一次太贵，卡的状态在详情页说明。 */
export const failureReason = (view: DownloadTaskView): string => explainFailure(view.errorMessage).reason;

/**
 * 历史行的次信息。已完成的写「大小 · 来源站点 · 时间」，未完成的先写状态；失败的原因另外成行。
 * `notes` 是其他域补充的一句，如正在上传的速度。
 */
export function historyLine(view: DownloadTaskView, notes: readonly string[], datedHeaders: boolean): string {
  const place = view.source === "remote" ? deviceName(view.toDevice) : null;
  const site = sourceSite(view);
  switch (view.state) {
    case "completed": {
      const label = view.fileMissing ? t("statusFileMissing") : view.duplicateDownload ? t("statusDuplicateDownload") : null;
      const size = fmt.bytes(Math.max(view.sizeBytes, view.downloadedBytes));
      const time = finishedAt(view.completedAtSecs || view.createdAtSecs, datedHeaders);
      return join([place, label, size, site, time, ...notes]);
    }
    case "failed":
      return join([place, amount(view), site]);
    case "paused":
      return join([place, t("statusPaused"), amount(view), site]);
    case "pending":
      return join([place, isRecording(view) ? t("liveRecording") : pendingText(view), amount(view), site]);
    default:
      // 收不到那台设备的新进度时，速度是断开前的数值，不显示。
      if (view.source === "remote" && receivers(session.current().data)(view.toDevice).online !== true) {
        return join([place, t("appRemoteLastKnown", { status: t("statusDownloading") }), amount(view)]);
      }
      return join([place, t(isRecording(view) ? "liveRecording" : "statusDownloading"), amount(view), view.speed ? fmt.speed(view.speed) : null]);
  }
}
