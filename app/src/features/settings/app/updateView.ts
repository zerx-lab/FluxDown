// 更新页此刻显示什么：出错用横幅，其余是一张卡片，写明状态、进度与能做的事。
import type { AppUpdateStatus } from "../../../bridge";
import { fmt, t, translate } from "../../../i18n";
import type { UpdateStatusDto } from "../../../shared/protocol";
import { downloadPercent, failureKey, manualReasonKey, manualUrl } from "../../../shared/update";
import { openOutside } from "../../../shell";
import type { ButtonAction } from "../../../ui";
import { LINKS } from "./links";
import {
  cancelUpdate,
  checkUpdate,
  downloadUpdate,
  installUpdate,
  isSkipped,
  skipUpdate,
  type UpdateAction,
} from "./update";

export interface UpdateView {
  title: string;
  detail?: string;
  failed?: boolean;
  /** 原始错误，收在「详情」里。 */
  raw?: string;
  /** 0–1；没有进度时不给出。 */
  progress?: number;
  busy?: boolean;
  /** 第一个是主要动作。 */
  actions: readonly ButtonAction[];
}

/** 安装包形态固定，补上后可以用共用的判定。 */
const asShared = (now: AppUpdateStatus): UpdateStatusDto => ({ ...now, installKind: "androidApk" });

export function updateView(now: AppUpdateStatus, running: UpdateAction | null): UpdateView {
  const { latestVersion: version } = now;
  const check: ButtonAction = {
    label: t(now.checkedAtMs === 0 ? "checkUpdate" : "recheck"),
    icon: "refresh-cw",
    busy: running === "check",
    onPress: () => void checkUpdate(),
  };
  const download = (label: string): ButtonAction => ({
    label,
    icon: "download",
    busy: running === "download",
    onPress: () => void downloadUpdate(),
  });
  const install = (label: string): ButtonAction => ({
    label,
    icon: "package-check",
    busy: running === "install",
    onPress: () => void installUpdate(),
  });
  const cancel: ButtonAction = {
    label: t("cancel"),
    icon: "x",
    busy: running === "cancel",
    onPress: () => void cancelUpdate(),
  };
  const openSite: ButtonAction = {
    label: t("updateFailedOpenSite"),
    icon: "external-link",
    onPress: () => void openOutside(manualUrl(asShared(now)) ?? LINKS.site),
  };
  const skipped = isSkipped(now);
  const skip: ButtonAction[] = skipped
    ? []
    : [{ label: t("skipThisVersion"), busy: running === "skip", onPress: () => void skipUpdate(version) }];
  const skippedNote = skipped ? t("appUpdateSkipped") : undefined;

  switch (now.phase) {
    case "checking":
      return { title: t("appHostChecking"), busy: true, actions: [] };
    case "downloading":
      return {
        title: t("appHostUpdateDownloading", { version }),
        detail: `${fmt.bytes(now.downloadedBytes)} / ${fmt.bytes(now.assetSize)}`,
        progress: downloadPercent(asShared(now)) / 100,
        actions: [cancel],
      };
    case "installing":
      if (!now.installerClosed) {
        return { title: t("mobileUpdateInstalling"), detail: t("appUpdateConfirmInSystem"), busy: true, actions: [] };
      }
      return {
        title: t("appUpdateInstallerClosed"),
        detail: t("mobileUpdateInstallerClosed"),
        actions: [
          install(t("browserExtensionReinstall")),
          { label: t("mobileUpdateChooseInstaller"), icon: "package-open", onPress: () => void installUpdate(true) },
          cancel,
        ],
      };
    case "failed":
      return failedView();
  }
  if (!now.hasUpdate) {
    if (now.checkedAtMs === 0) return { title: t("appHostUpdateUnknown"), actions: [check] };
    const time = fmt.relative(now.checkedAtMs / 1000);
    return { title: t("upToDate"), detail: t("appHostUpdateChecked", { time }), actions: [check] };
  }
  if (now.manualReason) {
    const reason =
      now.manualReason === "managedPackage" ? "mobileUpdateManualStore" : manualReasonKey(now.manualReason, "androidApk");
    return { title: t("appHostUpdateTo", { version }), detail: translate(reason), actions: [openSite, ...skip] };
  }
  if (now.phase === "ready") {
    return {
      title: t("appHostUpdateReady", { version }),
      detail: skippedNote ?? t("appUpdateKeepsData"),
      actions: [install(t("mobileUpdateInstallButton")), ...skip],
    };
  }
  return {
    title: t("appHostUpdateTo", { version }),
    detail: skippedNote,
    actions: [download(t("downloadUpdate", { size: fmt.bytes(now.assetSize) })), ...skip],
  };

  function failedView(): UpdateView {
    const { failure, errorDetail } = now;
    const detail = translate(failureKey(failure, "androidApk"));
    const raw = errorDetail || undefined;
    if (!now.hasUpdate) return { title: t("appHostCheckFailed"), detail, raw, failed: true, actions: [check] };
    // 用户自己取消的不算出错，包还在。
    if (failure === "elevationCancelled") {
      return {
        title: t("appHostUpdateReady", { version }),
        detail: t("mobileUpdateInstallCancelled"),
        actions: [install(t("mobileUpdateInstallButton")), ...skip],
      };
    }
    const downloaded = failure === "install" || failure === "installIncomplete";
    const retry = downloaded ? install(t("mobileRetry")) : download(t("mobileRetry"));
    return { title: t("updateFailedTitle"), detail, raw, failed: true, actions: [retry, openSite] };
  }
}
