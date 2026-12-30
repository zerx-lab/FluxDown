import { launch } from "../../bridge";
import { isReplaceableUrl } from "../../shared/downloads";
import type { DownloadDiagnosticReport, TaskDto } from "../../shared/protocol";

/** 商店版可连接其他主机，只提供普通下载的诊断，不显示该版本未提供的任务类型与建议。 */
export function diagnosableTask(task: TaskDto): boolean {
  return launch.flavor !== "store" || isReplaceableUrl(task.url);
}

const FULL_ONLY_FACTS = new Set(["btLimit", "btTrackerProxy", "connectedPeers", "seeding", "seedQueued"]);

export function displayReport(report: DownloadDiagnosticReport): DownloadDiagnosticReport {
  if (launch.flavor !== "store") return report;
  return { ...report, findings: report.findings.filter((item) => !FULL_ONLY_FACTS.has(item.code)) };
}
