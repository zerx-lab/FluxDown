// 一个远程任务的全部信息与动作。
import type { JSX } from "nsh";
import { cleanup, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { fmt, t } from "../../i18n";
import { buildRemoteView, copyableShareUrl, parseTimestampSecs } from "../../shared/downloads";
import type { RemoteTaskDto } from "../../shared/protocol";
import { folderName, type SheetControl, type Sheets } from "../../shell";
import { Banner, Button, FlowTrack, Row, Section, Sheet, Text } from "../../ui";
import { usePhone } from "../devices/phone";
import { copyText, flowState } from "../group/actions";
import { linkShown } from "../task/name";
import { actionsFor, blockedReason, commandSending, commandText, failureToast, type RemoteAction, runAction, taskName } from "./commands";
import { type Device, findDevice, tasksOf } from "./device";
import { ACTION_ICON, actionLabel, failureOf, reportedStatus, sizeText } from "./TaskRow";

export function TaskSheet(props: { params: Sheets["remoteTask"]; sheet: SheetControl }): JSX.Element {
  const phone = usePhone(() => props.sheet.open);
  const device = () => findDevice(phone.data(), props.params.target);
  const task = () => tasksOf(phone.data(), device()).find((item) => item.id === props.params.taskId);
  const found = (): { device: Device; task: RemoteTaskDto } | undefined => {
    const [owner, item] = [device(), task()];
    return owner && item ? { device: owner, task: item } : undefined;
  };

  /** 面板开着时短提示不显示，失败原因写在面板里。 */
  const failure = signal<string | null>(null);
  let gone = false;
  cleanup(() => {
    gone = true;
  });
  const showing = () => !gone && untracked(() => props.sheet.open);
  const report = (text: string) => {
    if (!showing()) {
      failureToast(text);
      return;
    }
    Haptics.notification("error");
    failure.set(text);
  };
  const run = async (current: { device: Device; task: RemoteTaskDto }, action: RemoteAction) => {
    failure.set(null);
    const finished = await runAction(phone, current.device, current.task, action, report);
    if (finished && showing()) props.sheet.onClose();
  };

  return (
    <Sheet
      {...props.sheet}
      title={task() === undefined ? t("remoteTasksGroup") : taskName(task()!)}
      footer={
        <If when={found()}>
          {(current) => (
            <View class="gap-2">
              <Each of={actionsFor(current().task)} key={(action) => action}>
                {(action, index) => (
                  <Button
                    block
                    variant={action() === "delete" ? "destructive" : index() === 0 ? "primary" : "secondary"}
                    icon={ACTION_ICON[action()]}
                    label={actionLabel(action())}
                    busy={commandSending(current().task)}
                    disabled={blockedReason(phone, current().device, action()) !== null}
                    onPress={() => void run(current(), action())}
                    testID={`remote-task-${action()}`}
                  />
                )}
              </Each>
            </View>
          )}
        </If>
      }
      testID="remote-task-sheet"
    >
      <View class="gap-4">
        <If when={failure()}>{(message) => <Banner tone="error" title={message()} />}</If>
        <If when={found()} else={<Missing loading={device() === undefined} />}>
          {(current) => <Details device={current().device} task={current().task} reason={blockedReason(phone, current().device, "pause")} />}
        </If>
      </View>
    </Sheet>
  );
}

function Missing(props: { loading: boolean }): JSX.Element {
  return (
    <If when={!props.loading}>
      <Text tone="muted">{t("appRemoteTaskGone")}</Text>
    </If>
  );
}

function Details(props: { device: Device; task: RemoteTaskDto; reason: string | null }): JSX.Element {
  const view = () => buildRemoteView(props.task);
  const live = () => props.device.receiver.online === true;
  const link = () => (linkShown(props.task.url) ? copyableShareUrl(view()) : "");
  const created = () => parseTimestampSecs(props.task.createdAt);
  return (
    <View class="gap-4">
      <If when={failureOf(props.task)}>{(message) => <Banner tone="error" title={t("statusError")} message={message()} />}</If>
      <If when={props.reason}>{(message) => <Banner tone="warning" title={message()} />}</If>
      <If when={view().state === "downloading" || view().state === "paused"}>
        <FlowTrack
          id={`remote-sheet-${props.task.id}`}
          value={view().sizeBytes > 0 ? view().progress : null}
          totalBytes={view().sizeBytes}
          state={live() ? flowState(view()) : "waiting"}
          accessibilityLabel={taskName(props.task)}
        />
      </If>
      <Section>
        <Row
          title={t("accountDeviceFieldOnline")}
          value={[reportedStatus(props.task, live()), sizeText(view())].filter((part) => part !== "").join(" · ")}
          description={commandText(props.task, props.device.name) ?? undefined}
        />
        <Row title={t("deviceSection")} value={props.device.name} />
        <Row title={t("saveDir")} description={folderName(props.task.saveDir || (props.device.target?.defaultSaveDir ?? "")) || t("appRemoteDefaultDir")} />
        <If when={created() > 0}>
          <Row title={t("appRemoteSentAt")} value={fmt.dateTime(created())} />
        </If>
        <If when={link()}>
          {(url) => (
            <Row
              title={t("detailActionCopyLink")}
              description={url()}
              icon="copy"
              accessory="none"
              onPress={() => void copyText(url())}
            />
          )}
        </If>
      </Section>
    </View>
  );
}
