// 当前主机连不上的说明：根页列表上方的横幅（DESIGN §3.3），以及从没连上过时二级页的占位。
// 连接中与重连中只在主机标签上说明，不重复。
import type { JSX } from "nsh";
import type { BridgeError } from "../bridge";
import { launch } from "../bridge";
import { t, translate } from "../i18n";
import type { UpdateStatusDto } from "../shared/protocol";
import { failureKey, manualLine, statusLine, updateLineText } from "../shared/update";
import { type HostUpdateState, hosts, hostUpdate, session } from "../store";
import { Banner, type BannerProps, type ButtonAction, EmptyState } from "../ui";
import { hostErrorText, needsPairing } from "./hostText";
import { updateAppActions, updateMismatchedHost } from "./hostUpdate";
import { router } from "./router";

/** 放进下载、订阅、设置三个根页的 `Page banner`；连接正常时不占位置。 */
export function HostBanner(): JSX.Element {
  return <If when={hostProblem()}>{(problem) => <Banner {...problem()} />}</If>;
}

/**
 * 从没连上过当前主机，页面没有东西可显示：写明哪一台、为什么、怎么办；还在连接时只说正在连接。
 * `HostScoped` 里的二级页连不上时自动换成它。没有骨架、读到的又只有默认值的页，连接期间自己放它。
 */
export function HostUnreached(): JSX.Element {
  const name = () => hosts.name(session.hostId());
  return (
    <If when={hostProblem()} else={<EmptyState title={t("appNewConnecting", { host: name() })} />}>
      {(problem) => (
        <EmptyState
          icon="cloud-off"
          title={t("appHostNeverConnected", { name: name() })}
          message={problem().message}
          actions={problem().actions}
        />
      )}
    </If>
  );
}

/** 当前主机为什么连不上、能做什么；连接中、重连中与正常时为 null。响应式。 */
export function hostProblem(): BannerProps | null {
  const hostId = session.hostId();
  // 主机重启期间会反复重开会话，先看更新的进展，再看会话。
  const update = hostUpdate.of(hostId);
  if (update !== null) return mismatch(hostId, update);
  const error = session.phase() === "failed" ? session.error() : null;
  return error === null ? null : unreachable(hostId, error);
}

function retry(): ButtonAction {
  return { label: t("mobileRetry"), icon: "refresh-cw", onPress: () => void session.retry() };
}

function change(): ButtonAction {
  return { label: t("mobileHostSwitchTitle"), onPress: () => router.present({ name: "hosts" }) };
}

function unreachable(hostId: string, error: BridgeError): BannerProps {
  const host = hosts.get(hostId);
  const repair: ButtonAction = {
    label: t("mobileHostRepair"),
    icon: "link",
    onPress: () => router.present({ name: "pairing", fingerprint: host?.linkFingerprint ?? undefined, address: host?.endpoint }),
  };
  return {
    tone: "warning",
    title: t("appHostUnreachable", { name: hosts.name(hostId) }),
    message: hostErrorText(hostId, error),
    actions: [needsPairing(hostId, error) ? repair : retry(), change()],
  };
}

/** 协议版本不同：写明双方版本、该更新哪一端，以及更新的进展。 */
function mismatch(hostId: string, state: HostUpdateState): BannerProps {
  const { stage, hostVersion, status, error } = state;
  const name = hosts.name(hostId);
  const title = t("appHostVersionTitle", { name });
  const updating = t("appHostUpdating", { name });
  const versions = hostVersion === null ? "" : t("appHostVersions", { host: hostVersion, app: launch.appVersion });

  switch (stage) {
    case "checking":
      return { tone: "info", title, message: t("appHostUpdateChecking"), actions: [change()] };
    case "appOlder":
      return { tone: "warning", title, message: versions + t("appHostUpdateApp"), actions: [...updateAppActions(), change()] };
    case "unreadable":
      return { tone: "warning", title, message: t("appHostUpdateBoth"), actions: [retry(), change()] };
    case "manual":
      return { tone: "warning", title, message: versions + manualText(status), actions: [retry(), change()] };
    case "available": {
      const updateHost: ButtonAction = {
        label: t("appHostUpdate"),
        icon: "download",
        onPress: () => void updateMismatchedHost(hostId, state),
      };
      const actions = [updateHost, change()];
      if (error !== null) {
        const message = hostErrorText(hostId, error);
        return { tone: "error", title: t("appHostUpdateFailed", { name }), message, actions };
      }
      if (status?.phase === "failed") {
        const message = translate(failureKey(status.failure, status.installKind));
        return { tone: "error", title: t("appHostUpdateFailed", { name }), message, detail: status.errorDetail, actions };
      }
      return { tone: "warning", title, message: versions + t("appHostUpdateHost"), actions };
    }
    case "downloading": {
      const line = status && statusLine(status);
      const progress = line ? updateLineText(translate, line) : "";
      return {
        tone: "info",
        title: updating,
        message: error === null ? progress : t("appHostCancelFailed"),
        actions: [{ label: t("cancel"), onPress: () => void hostUpdate.cancel(hostId) }],
      };
    }
    case "installing":
      return { tone: "info", title: updating, message: t("appHostInstalling") };
    case "restarting":
      return { tone: "info", title: updating, message: t("appHostRestarting") };
    case "timedOut": {
      const wait: ButtonAction = { ...retry(), onPress: () => void hostUpdate.start(hostId) };
      return {
        tone: "error",
        title: t("appHostUnreachable", { name }),
        message: t("appHostRestartTimeout"),
        actions: [wait, change()],
      };
    }
  }
}

/** 不能从这里更新的办法；没有原因就是主机所在渠道没有更高的版本。 */
function manualText(status: UpdateStatusDto | null): string {
  const line = status && manualLine(status);
  return line ? updateLineText(translate, line) : t("appHostUpdateNone");
}
