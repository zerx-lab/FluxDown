// 主机页「版本与更新」此刻显示什么（DESIGN §3.3）：有问题用横幅，进行中用进度，其余是一行说明。
import { launch } from "../../bridge";
import { fmt, t, translate } from "../../i18n";
import type { UpdateStatusDto } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { canInstall, downloadPercent, failureKey, manualLine, manualUrl, updateLineText } from "../../shared/update";
import { hostErrorText, openOutside, reasonOf, updateAppActions, updateMismatchedHost } from "../../shell";
import { type HostUpdateState, hosts, hostUpdate, session } from "../../store";
import type { BannerProps, ButtonAction } from "../../ui";
import { isUpdating, updateProblem, updateRun, waitAgain } from "./updateRuns";

export interface UpdateProgress {
  title: string;
  detail?: string;
  /** 0–1；总量未知时为 null。 */
  value: number | null;
  actions?: readonly ButtonAction[];
  error?: string | null;
}

export interface UpdateNote {
  title: string;
  description?: string;
  busy?: boolean;
  actions?: readonly ButtonAction[];
}

export interface UpdateView {
  banner?: BannerProps;
  progress?: UpdateProgress;
  note?: UpdateNote;
}

/** 主机页对协议相同的主机能做的事，以及上一次没做成的原因。 */
export interface UpdateCommands {
  check(): void;
  install(): void;
  cancel(): void;
  checking: boolean;
  /** 没有出错时为 null。 */
  checkError: unknown;
  cancelFailed: boolean;
}

function downloadPage(status: UpdateStatusDto | null): ButtonAction[] {
  const url = status && manualUrl(status);
  return url ? [{ label: t("appHostDownloadPage"), icon: "external-link", onPress: () => void openOutside(url) }] : [];
}

/** 失败原因；换不掉程序的便携版等另有恢复办法。 */
function failureText(status: UpdateStatusDto): string {
  const manual = manualLine(status);
  const reason = translate(failureKey(status.failure, status.installKind));
  return manual === null ? reason : `${reason}\n${updateLineText(translate, manual)}`;
}

function downloading(status: UpdateStatusDto | null): UpdateProgress {
  if (status === null) return { title: t("appHostUpdatingShort"), value: null };
  const { latestVersion: version, assetSize, downloadedBytes } = status;
  const known = assetSize > 0;
  return {
    title: t("appHostUpdateDownloading", { version }),
    detail: known ? `${fmt.bytes(Math.min(downloadedBytes, assetSize))} / ${fmt.bytes(assetSize)}` : undefined,
    value: known ? downloadPercent(status) / 100 : null,
  };
}

const cancelAction = (onPress: () => void): ButtonAction => ({ label: t("cancel"), icon: "x", onPress });

function working(name: string, detail?: string): UpdateView {
  return { progress: { title: t("appHostUpdating", { name }), detail, value: null } };
}

function timedOut(name: string, wait: () => void): UpdateView {
  const again: ButtonAction = { label: t("appHostWaitAgain"), icon: "refresh-cw", onPress: wait };
  return { banner: { tone: "error", title: t("appHostUnreachable", { name }), message: t("appHostRestartTimeout"), actions: [again] } };
}

/** 协议版本不同、打不开会话的主机。 */
export function mismatchView(hostId: string, state: HostUpdateState): UpdateView {
  const { stage, status, error, hostVersion } = state;
  const name = hosts.name(hostId);
  const versions = hostVersion === null ? "" : t("appHostVersions", { host: hostVersion, app: launch.appVersion });
  const again: ButtonAction = { label: t("mobileRetry"), icon: "refresh-cw", onPress: () => void session.probe(hostId) };
  switch (stage) {
    case "checking":
      return { note: { title: t("appHostUpdateChecking"), busy: true } };
    case "appOlder":
      return {
        banner: { tone: "warning", title: t("appHostTooNew"), message: versions + t("appHostUpdateApp"), actions: [...updateAppActions(), again] },
      };
    case "unreadable":
      return {
        banner: { tone: "warning", title: t("appHostVersionTitle", { name }), message: t("appHostUpdateBoth"), actions: [...updateAppActions(), again] },
      };
    case "manual": {
      const line = status && manualLine(status);
      const message = versions + (line ? updateLineText(translate, line) : t("appHostUpdateNone"));
      return { banner: { tone: "warning", title: t("appHostTooOld"), message, actions: [...downloadPage(status), again] } };
    }
    case "available": {
      const actions: ButtonAction[] = [
        { label: t("appHostUpdate"), icon: "download", onPress: () => void updateMismatchedHost(hostId, state) },
      ];
      if (error !== null) {
        const message = hostErrorText(hostId, error);
        return { banner: { tone: "error", title: t("appHostUpdateFailed", { name }), message, actions } };
      }
      if (status?.phase === "failed") {
        const message = failureText(status);
        return { banner: { tone: "error", title: t("appHostUpdateFailed", { name }), message, detail: status.errorDetail, actions } };
      }
      return { banner: { tone: "warning", title: t("appHostTooOld"), message: versions + t("appHostUpdateHost"), actions } };
    }
    case "downloading":
      return {
        progress: {
          ...downloading(status),
          actions: [cancelAction(() => void hostUpdate.cancel(hostId))],
          error: error === null ? null : t("appHostCancelFailed"),
        },
      };
    case "installing":
      return working(name, t("appHostInstalling"));
    case "restarting":
      return working(name, t("appHostRestarting"));
    case "timedOut":
      return timedOut(name, () => void hostUpdate.start(hostId));
  }
}

/** 协议相同的主机。`status` 为 null：没有连着，只剩从这里发起的更新可说。 */
export function updateView(hostId: string, status: UpdateStatusDto | null, commands: UpdateCommands): UpdateView {
  const name = hosts.name(hostId);
  const run = updateRun(hostId);
  const problem = updateProblem(hostId);
  if (run?.stage === "restarting") return working(name, t("appHostRestarting"));
  if (status === null) {
    if (run !== undefined) return working(name);
    return problem?.kind === "timedOut" ? timedOut(name, () => void waitAgain(hostId)) : {};
  }

  const install: ButtonAction = { label: t("appHostUpdate"), icon: "download", onPress: commands.install };
  const check: ButtonAction = { label: t("mobileRetry"), icon: "refresh-cw", onPress: commands.check };
  if (status.phase === "downloading") {
    return {
      progress: {
        ...downloading(status),
        // 主机自己在后台下载时，还可以要求下完就装。
        actions: [...(run === undefined && canInstall(status) ? [install] : []), cancelAction(commands.cancel)],
        error: commands.cancelFailed ? t("appHostCancelFailed") : null,
      },
    };
  }
  if (run !== undefined || isUpdating(status)) {
    return working(name, status.phase === "installing" ? t("appHostInstalling") : undefined);
  }
  if (commands.checkError !== null) {
    const known = status.phase === "failed";
    const message = known ? failureText(status) : reasonOf(commands.checkError, name);
    const detail = known ? status.errorDetail : undefined;
    return { banner: { tone: "error", title: t("appHostCheckFailed"), message, detail, actions: [check] } };
  }
  if (status.phase === "checking" || commands.checking) return { note: { title: t("appHostChecking"), busy: true } };

  const actions = canInstall(status) ? [install] : status.hasUpdate ? downloadPage(status) : [check];
  const failed = { tone: "error" as const, title: t("appHostUpdateFailed", { name }), actions };
  if (problem?.kind === "refused") {
    const { error } = problem;
    const message = error instanceof RpcError ? reasonOf(error, name) : hostErrorText(hostId, error);
    return { banner: { ...failed, message } };
  }
  if (status.phase === "failed") {
    const title = status.hasUpdate ? failed.title : t("appHostCheckFailed");
    return { banner: { ...failed, title, message: failureText(status), detail: status.errorDetail } };
  }
  if (problem?.kind === "unchanged") {
    return { banner: { ...failed, message: t("appHostUpdateUnchanged", { version: status.currentVersion }) } };
  }
  return { note: noteOf(status, install) };
}

function noteOf(status: UpdateStatusDto, install: ButtonAction): UpdateNote {
  const { hasUpdate, latestVersion: version, phase, checkedAtMs } = status;
  if (hasUpdate) {
    const manual = manualLine(status);
    if (manual !== null) {
      const description = updateLineText(translate, manual);
      return { title: t("appHostUpdateManual", { version }), description, actions: downloadPage(status) };
    }
    const title = t(phase === "ready" ? "appHostUpdateReady" : "appHostUpdateTo", { version });
    return { title, description: t("appHostUpdateRestarts"), actions: canInstall(status) ? [install] : [] };
  }
  if (checkedAtMs === 0) return { title: t("appHostUpdateUnknown") };
  return { title: t("upToDate"), description: t("appHostUpdateChecked", { time: fmt.relative(checkedAtMs / 1000) }) };
}
