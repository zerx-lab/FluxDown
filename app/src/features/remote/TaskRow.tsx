// 发给别的设备的一个任务。
import type { JSX } from "nsh";
import { effect, untracked, View } from "nsh";
import { fmt, t } from "../../i18n";
import { buildRemoteView, copyableShareUrl, type DownloadTaskView } from "../../shared/downloads";
import type { RemoteTaskDto } from "../../shared/protocol";
import { router } from "../../shell";
import { type ActionEntry, ContextMenu, FileIcon, FlowTrack, IconButton, type IconName, PAGE_COLUMN, Row, type RowMargin } from "../../ui";
import type { Phone } from "../devices/phone";
import { copyText, flowState } from "../group/actions";
import { explainFailure } from "../task/failure";
import { actionsFor, blockedReason, commandSending, commandText, type RemoteAction, runAction, settleCommand, taskName } from "./commands";
import type { Device } from "./device";

export const ACTION_ICON: Record<RemoteAction, IconName> = { pause: "pause", resume: "play", retry: "rotate-cw", delete: "trash-2" };

export function actionLabel(action: RemoteAction): string {
  switch (action) {
    case "pause":
      return t("pause");
    case "resume":
      return t("resume");
    case "retry":
      return t("mobileRetry");
    case "delete":
      return t("deleteTask");
  }
}

function statusText(task: RemoteTaskDto): string {
  switch (task.status) {
    case "pending":
      return t("appRemotePending");
    case "accepted":
      return t("statusPending");
    case "downloading":
      return t("statusDownloading");
    case "paused":
      return t("statusPaused");
    case "completed":
      return t("statusCompleted");
    case "failed":
      return t("statusError");
    case "canceled":
      return t("statusCanceled");
    default:
      return t("mobileRemoteStatusUnknown");
  }
}

export function sizeText(view: DownloadTaskView): string {
  if (view.sizeBytes <= 0) return view.downloadedBytes > 0 ? fmt.bytes(view.downloadedBytes) : "";
  if (view.state === "completed") return fmt.bytes(view.sizeBytes);
  return `${fmt.bytes(view.downloadedBytes)} / ${fmt.bytes(view.sizeBytes)}`;
}

/** 任务状态；设备不在线或不知道在不在线（`live` 为 false）时，「下载中」写成最后回报的状态。 */
export const reportedStatus = (task: RemoteTaskDto, live: boolean): string =>
  task.status === "downloading" && !live ? t("appRemoteLastKnown", { status: statusText(task) }) : statusText(task);

/** 设备离线时速度与剩余时间是最后一次的数值，不显示。 */
function detailOf(task: RemoteTaskDto, view: DownloadTaskView, live: boolean): string {
  const downloading = task.status === "downloading";
  const parts = downloading && live ? [] : [reportedStatus(task, live)];
  parts.push(sizeText(view));
  if (downloading && live) {
    if (view.speed) parts.push(fmt.speed(view.speed));
    if (view.etaSeconds !== null) parts.push(fmt.eta(view.etaSeconds));
  }
  return parts.filter((part) => part !== "").join(" · ") || statusText(task);
}

export const failureOf = (task: RemoteTaskDto): string | null =>
  task.status === "failed" ? explainFailure(task.error ?? "").reason : null;

export function TaskRow(props: {
  phone: Phone;
  device: Device;
  target: string;
  task: RemoteTaskDto;
  first: boolean;
  margin?: RowMargin;
}): JSX.Element {
  const view = () => buildRemoteView(props.task);
  const name = () => taskName(props.task);
  const actions = () => actionsFor(props.task);
  const primary = () => actions().find((action) => action !== "delete");
  const live = () => props.device.receiver.online === true;

  effect(() => {
    const { task } = props;
    untracked(() => settleCommand(task));
  });

  const run = (action: RemoteAction) => void runAction(props.phone, props.device, props.task, action);
  const menu = (): ActionEntry[] => {
    const entries: ActionEntry[] = actions().map((action) => {
      const reason = blockedReason(props.phone, props.device, action);
      return {
        id: action,
        label: actionLabel(action),
        icon: ACTION_ICON[action],
        destructive: action === "delete",
        disabled: reason !== null,
        detail: reason ?? undefined,
        onSelect: () => run(action),
      };
    });
    const link = copyableShareUrl(view());
    if (link !== "") {
      const at = entries.findIndex((entry) => entry !== "divider" && entry.id === "delete");
      const copy: ActionEntry = { id: "copy", label: t("detailActionCopyLink"), icon: "copy", onSelect: () => void copyText(link) };
      entries.splice(at < 0 ? entries.length : at, 0, copy);
    }
    return entries;
  };
  /** 走到一半的才画进度。 */
  const flowing = () => {
    const current = view();
    return current.state === "downloading" || (current.state === "paused" && current.downloadedBytes > 0) ? current : undefined;
  };

  return (
    <View class={PAGE_COLUMN}>
      <ContextMenu title={name()} surface={props.margin === "page" ? "background" : "card"} items={menu()}>
        <Row
          title={name()}
          description={commandText(props.task, props.device.name) ?? (props.task.status === "failed" ? undefined : detailOf(props.task, view(), live()))}
          error={failureOf(props.task)}
          errorLines={2}
          leading={<FileIcon name={name()} kind={view().kind} />}
          control={
            <If when={primary()}>
              {(action) => (
                <IconButton
                  icon={ACTION_ICON[action()]}
                  label={`${actionLabel(action())} ${name()}`}
                  tone="primary"
                  busy={commandSending(props.task)}
                  disabled={blockedReason(props.phone, props.device, action()) !== null}
                  onPress={() => run(action())}
                />
              )}
            </If>
          }
          onPress={() => router.present({ name: "remoteTask", target: props.target, taskId: props.task.id })}
          accessory="none"
          margin={props.margin}
          separator={!props.first}
          testID={`remote-${props.task.id}`}
        />
        <If when={flowing()}>
          {(current) => (
            <View class={`pb-3 pl-15 pr-4 ${props.margin === "page" ? "@[600px]:pl-17 @[600px]:pr-6" : ""}`}>
              <FlowTrack
                id={`remote-${props.task.id}`}
                value={current().sizeBytes > 0 ? current().progress : null}
                totalBytes={current().sizeBytes}
                state={live() ? flowState(current()) : "waiting"}
                accessibilityLabel={name()}
              />
            </View>
          )}
        </If>
      </ContextMenu>
    </View>
  );
}
