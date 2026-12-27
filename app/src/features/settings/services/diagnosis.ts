// 主机诊断的规则：哪些检查对手机有意义、能做哪些修复，以及可以粘贴到反馈里的报告。
import { t } from "../../../i18n";
import { RpcError } from "../../../shared/reducer";
import type { DaemonDiagnosticsDescribe, DiagnosticCheckDto, DiagnosticRepairParams, DiagnosticsReportDto } from "../../../shared/protocol";
import { reasonOf } from "../../../shell";
import type { StatusTone } from "../../../ui";
import { wordOf } from "./text";

/** 只和那台电脑的桌面、浏览器有关的检查，在手机上既看不懂也处理不了。 */
const DESKTOP_CHECKS: ReadonlySet<string> = new Set([
  "nmh_binary", "nmh_manifest", "nmh_browser", "nmh_relay", "nmh_launch", "nmh_policy", "nmh_ownership", "nmh_comspec",
  "url_protocol", "torrent_association", "autostart", "notifications", "elevated_run",
]);

/** 会在那台电脑上弹窗或打开目录的修复。 */
const DESKTOP_REPAIRS: ReadonlySet<string> = new Set([
  "reregister", "use_this_install", "register", "open_log_dir", "openLogDir", "test_notification", "fix_dir_access", "enable_autostart", "open_settings", "fix_comspec",
]);

const REPAIR_FAILURES: Readonly<Record<string, () => string>> = {
  elevationCancelled: () => t("doctorRepairCancelled"),
  elevationUnavailable: () => t("doctorRepairUnavailable"),
  runningElevated: () => t("doctorRepairRunningElevated"),
  repairIncomplete: () => t("doctorRepairIncomplete"),
  repairNotApplicable: () => t("doctorRepairNotApplicable"),
};

export const LEVEL_TONES: Readonly<Record<DiagnosticCheckDto["level"], StatusTone>> = { ok: "success", warn: "warning", error: "error", info: "idle" };

export const isIssue = (check: DiagnosticCheckDto): boolean => check.level === "warn" || check.level === "error";

type Hints = Readonly<Record<string, () => string>>;

let componentHints: Hints | null = null;

/** 外部组件的检查在手机上怎么说，按主机给出的提示编号。只有完整版登记。 */
export function registerComponentHints(hints: Hints): void {
  componentHints = hints;
}

/** 有问题的排在前面，其余保持主机给出的次序。没有登记组件说明的版本不提供外部组件，也就不列出对它们的检查。 */
export function visibleChecks(report: DiagnosticsReportDto): DiagnosticCheckDto[] {
  const shown = report.checks.filter((check) => !DESKTOP_CHECKS.has(check.id) && (componentHints !== null || check.id !== "component"));
  return [...shown.filter((check) => check.level === "error"), ...shown.filter((check) => check.level === "warn"), ...shown.filter((check) => !isIssue(check))];
}

export const checkTitle = (check: DiagnosticCheckDto): string => wordOf("doctorCheck", check.id) ?? check.id;

export const checkHint = (check: DiagnosticCheckDto): string => (check.hint === "" ? "" : (componentHints?.[check.hint]?.() ?? wordOf("doctorHint", check.hint) ?? ""));

/** 能在手机上触发的修复与按钮文字；没有对应文字的动作不提供。 */
export function repairOf(check: DiagnosticCheckDto): { label: string; params: DiagnosticRepairParams } | null {
  if (check.repair === null || DESKTOP_REPAIRS.has(check.repair.action)) return null;
  const label = wordOf("doctorAction", check.repair.action);
  return label === null ? null : { label, params: check.repair };
}

export function repairFailure(error: unknown, host: string): string {
  const known = error instanceof RpcError && error.reason !== undefined ? REPAIR_FAILURES[error.reason] : undefined;
  return known?.() ?? reasonOf(error, host);
}

export interface Diagnosis {
  report: DiagnosticsReportDto;
  /** 下载服务没有连上时取不到。 */
  service: DaemonDiagnosticsDescribe | null;
}

/** 给维护者看的，所以字段名不翻译。 */
export function reportText(hostName: string, { report, service }: Diagnosis): string {
  const lines = [
    `FluxDown ${report.appVersion} · ${report.platform} · ${new Date(report.generatedAtUnixMs).toISOString()}`,
    `host: ${hostName}`,
    `agent data dir: ${report.agentDataDir}`,
    `daemon connected: ${report.daemonConnected}`,
  ];
  if (service !== null) lines.push(`daemon: ${service.tasks} tasks, ${service.queues} queues, ${service.groups} groups, log dir ${service.logDir}`);
  lines.push("");
  for (const check of visibleChecks(report)) {
    const target = check.target === "" ? "" : ` (${check.target})`;
    const hint = checkHint(check);
    lines.push(`[${check.level.toUpperCase()}] ${checkTitle(check)}${target}: ${check.detail}${hint === "" ? "" : `\n    ${hint}`}`);
  }
  return lines.join("\n");
}
